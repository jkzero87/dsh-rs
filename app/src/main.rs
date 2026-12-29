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
mod pair_state;
mod theme;
// ASK task (Juan 2026-12-23): the question/option block split.
mod ask;
mod cli;
mod clock;
mod commands;
mod mentions;
mod popup;
mod widths;
// The 2026-12-26 task: the window opens where Juan left it — the bounds
// and the state saved 300 ms after the last change.
mod window_state;
// The 2026-12-26 task (STEP 2): the window's place under X11 — the
// module moves the window after it is shown; it does nothing without
// an Xcb handle (Wayland).
mod x11_place;
mod sending;
mod server_events;
mod transcript;
mod composer;
mod eta;
// Images task (Juan 2026-12-23): thumbnails for the pasted image markers.
mod images;
// Attachments task (Juan 2026-12-25): attachments live beside the text,
// never in the text box; the stored form of a message or a draft carries
// one marker per attachment.
mod attachments;
mod sidebar;
mod session_actions;
mod strip;
// The 2026-12-26 task: the SPEED cell's lamp — the pure state function,
// the lamp element and the ask loop's data live here.
mod pulse;
// New dock step 2/3: the SPEED gauge — the needle angle, the point rotation
// and the 200 x 200 gauge element the wide dock's SPEED cell draws.
mod gauge;
// The 2026-12-26 task: the needle's own view and the window's root — a
// needle tick notifies the sibling, and the chat behind it is reused.
mod needle_view;
// Title status task (Juan 2026-12-23): the title-bar git and GPU reads.
mod title_bar;
mod title_status;
// The yin-yang task (Juan 2026-12-28): the two GPU cells become one taijitu
// cell whose halves are the two cards.
mod yinyang;
// Model control task (Juan 2026-12-24): the model's state in the text box;
// from there the model starts and stops.
mod model_control;
// Settings task part 1 (Juan 2026-12-24): the new-session defaults, the look
// preferences, and the settings panel over the chat column.
mod settings;
// Two agents screen (Juan 2026-12-29): the data of the read-only screen
// over a dsh-pair run, pure from the home's texts, and the screen itself.
mod pair_run;
mod pair_view;
// Two agents screen flow (Juan 2026-12-29): the file and process side —
// read the phase of the pair home, start plan and run in a session of
// their own, discard a plan and stop a run by its process group.
mod pair_launch;
// File panel part 1 (Juan 2026-12-24): a click on a file in the chat opens
// it, read only, at the right of the chat.
mod file_panel;
// Review task (Juan 2026-12-25): the changes card's "Review" button opens a
// new session with the review request ready in the composer.
mod review;
// Dock-polish task STEP 3: the row tooltip's card and data.
use sidebar::{RowTooltip, SIDEBAR_LIST_OVERDRAW, SidebarItem, row_tooltip_card};
#[cfg(test)]
mod layout_test;

use client::{next_batch, Client, ClientOpts, ServerMsg};
use notify::NotifyEvent;

/// Test builds: the kinds of the desktop notifications the view sent, in
/// order — the lamp tests count them. The suite never posts a notification:
/// `notify::notify_event` is a stub under `cfg(test)`.
#[cfg(test)]
static TEST_NOTIFY_KINDS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
use state::{
    agent_step_runs, defer_sentence, parse_turn_changes, step_count, strip_step_prefix,
    todo_shown_status, AppMsg, ApprovalChoice, ApprovalStatus, ChatState, Changes, DeltaEffect,
    Item, ItemKind, Status, StepRun, TodoStatus,
};
use cli::{parse_args, resolve_server, send_test_notification};
use attachments::Attachment;
use clock::{
    civil_from_days, clock_label, elapsed_label, idle_worked_label, local_day_number,
    local_utc_offset_secs, worked_label,
};
use commands::{classify_send, repo_warning, SendKind};
use model_control::Engine;
use widths::{WidthDrag, WidthHandle};
use transcript::{first_line_preview, row_gap, RowMark};

actions!(chat, [Stop, FocusSessionSearch, NewSession, OpenSettings, OpenPair, ToggleSidebar]);

/// Context for app-level key bindings (Escape -> Stop when the input is not
/// focused; the input's own "Input" context handles Escape while focused and
/// propagates it here when there is nothing to dismiss).
const CHAT_CONTEXT: &str = "Chat";

const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Title status task: the interval between two title-bar reads while the
/// window is active or a session runs (Juan 2026-12-25); the loop wakes
/// every second and [`title_status::should_read`] decides when to read.
const TITLE_STATUS_INTERVAL: Duration = Duration::from_secs(5);

/// The 2026-12-26 task: the SPEED needle's loop interval — one wake every
/// 16 ms advances the needle and notifies, so the analog needle moves at
/// the frame rate.
const NEEDLE_TICK: Duration = Duration::from_millis(16);

/// The 2026-12-26 task: the ignition sweep. When title_status goes from a
/// state that is not Up to Up — and it is not the first read since the
/// window opened — the needle's target goes 0 -> 400 -> 0 in 1.2 s
/// (SWEEP_HALF each way, smoothstep), then it follows its own target. A
/// live rate that arrives during the sweep ends it.
const SWEEP_DURATION: Duration = Duration::from_millis(1200);
const SWEEP_HALF: Duration = Duration::from_millis(600);
const SWEEP_PEAK: f32 = 400.0;

/// The 2026-12-26 task: the number under the needle changes at most 5
/// times a second.
const NEEDLE_NUMBER_INTERVAL: Duration = Duration::from_millis(200);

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
/// Rustia (Juan 2026-12-24): new sessions start at low (it was "high").
const DEFAULT_NEW_SESSION_EFFORT: &str = "low";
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
    /// Markdown state per inner assistant-text item of an agent step,
    /// keyed by (step item index, inner item index). Made when the
    /// inner item appears; for a session loaded from its log, made
    /// when the block is opened.
    agent_text_states: HashMap<(usize, usize), Entity<TextViewState>>,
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
    /// The 2026-12-26 task: the texts "Send now" sent to the running turn
    /// with `session/steer`, in order. They join the task at its next step,
    /// without cutting it; the queue card draws each as a row with the
    /// muted label "Joins at the next step" until the matching
    /// `user/message` event draws the bubble. A turn that ends with texts
    /// still here sends them to the front of the queue; Stop sends them
    /// back to the text box with the queue, in order.
    joining: Vec<String>,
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
    /// The optional automatic review (2026-12-27): the turn of the last
    /// `turn/end` (`0` for none), whether it ended with "completed", and
    /// the last turn an automatic review started for (`0` for none, the
    /// once-per-turn guard). The `session.changes` card's turn is read from
    /// the card itself, so the review starts from whichever of the two
    /// events arrives second.
    auto_review_end_turn: u64,
    auto_review_end_completed: bool,
    auto_review_done_turn: u64,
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
            agent_text_states: HashMap::new(),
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
            joining: Vec::new(),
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
            // The optional automatic review: no turn seen yet.
            auto_review_end_turn: 0,
            auto_review_end_completed: false,
            auto_review_done_turn: 0,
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
    /// `from_text_box` says whether the carried text came from the text box:
    /// true for a prompt and a typed `/compact`, false for the CONTEXT
    /// detail's button. Only a box-carried resume may clean the box and
    /// empty the draft, and only when the session is the active one — the
    /// box is shared, so another session's text in it must survive.
    Resume {
        session: String,
        text: String,
        from_text_box: bool,
    },
    Events { session: String },
    /// Interrupt acks need no handling: the server ends the turn with an
    /// `idle` status like any other end (piece 10 step 3).
    Interrupt,
    /// The 2026-12-26 task: the "Send now" join. `session` and `text` name
    /// the text that left the box or the queue for the running turn; the
    /// answer says whether the turn took it (`accepted: true`). The row
    /// stays in `joining` until the matching `user/message` event; a
    /// `false`, an error or no answer send it back to the queue.
    Steer { session: String, text: String },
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
    /// The 2026-12-26 task: a `session/pulse` ask for the lamp — the
    /// answer feeds [`ChatView::pulse_answer`]; it needs no session state.
    /// The generation rides along (the 2026-12-26 repair): an answer of an
    /// older generation or of another session must not change the state
    /// nor the in-flight mark.
    Pulse { session: String, generation: u64 },
}

/// Dock-polish task STEP 2: at most this many list requests per turn when
/// the answer keeps missing the running session — the `request/header`
/// refresh plus the `step/start` retries.
const MAX_TURN_LIST_ASKS: u8 = 3;

/// Model control task (Juan 2026-12-24): what the model control in the text
/// box is doing. `None` when nothing is under way and nothing has failed.
enum ModelAction {
    /// The start script runs; the [`Instant`] is when it began, so the
    /// control counts the seconds up ("Starting… N s"). The engine is the
    /// one being started — kept as state (Juan 2026-12-24), though the text
    /// box draws the seconds only, so the field is not read yet.
    #[allow(dead_code)]
    Starting(Engine, Instant),
    /// The stop script (`chao`) runs ("Stopping…").
    Stopping,
    /// The last start or stop failed. It keeps the error — the tooltip's
    /// text — and whether it was a start or a stop: the control says
    /// "Could not start" or "Could not stop". It also keeps the model
    /// state read when it failed, which tells the title status loop when
    /// the failure is out of date (Juan 2026-12-25).
    Failed {
        kind: FailedKind,
        error: String,
        state: title_status::ModelState,
    },
}

/// Whether a [`ModelAction::Failed`] was a start or a stop (Juan
/// 2026-12-25).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FailedKind {
    Start,
    Stop,
}

/// Whether an action is under way (Juan 2026-12-25): `Starting` and
/// `Stopping` are; `None` and `Failed` are not — a failure never blocks
/// the next click, which replaces it. The guards of `start_model` and
/// `stop_model` use it.
fn action_under_way(action: &Option<ModelAction>) -> bool {
    match action {
        Some(ModelAction::Starting(..)) | Some(ModelAction::Stopping) => true,
        None | Some(ModelAction::Failed { .. }) => false,
    }
}

/// Whether a [`ModelAction::Failed`] is out of date (Juan 2026-12-25):
/// the fresh [`title_status::ModelState`] differs from the one the
/// failure keeps — the model moved on since it failed, so the error no
/// longer stands. Any other action is never out of date.
fn failed_is_out_of_date(action: &Option<ModelAction>, fresh: &title_status::ModelState) -> bool {
    match action {
        Some(ModelAction::Failed { state, .. }) => state != fresh,
        _ => false,
    }
}

/// The 2026-12-26 task: the ignition sweep's target at `elapsed` seconds —
/// 0 -> [`SWEEP_PEAK`] -> 0 in [`SWEEP_DURATION`], smoothstep each way
/// ([`SWEEP_HALF`] per way). Past the end it reads 0.
fn sweep_target(elapsed: f32) -> f32 {
    let half = SWEEP_HALF.as_secs_f32();
    let total = SWEEP_DURATION.as_secs_f32();
    let t = elapsed.clamp(0.0, total);
    if t <= half {
        SWEEP_PEAK * smoothstep(t / half)
    } else {
        SWEEP_PEAK * (1.0 - smoothstep((t - half) / half))
    }
}

/// Smoothstep: 3t² - 2t³, clamped to 0..1 — eases in and out.
fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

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
    /// The 2026-12-26 task: the sidebar's rows are a virtualized list —
    /// gpui's list state (the rows have different heights), the item
    /// model it builds from, and the sidebar width of the last frame (a
    /// change remeasures the list).
    sidebar_list_state: ListState,
    sidebar_items: Vec<SidebarItem>,
    rendered_sidebar_width: f32,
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
    /// Review task (Juan 2026-12-25): where the review diffs are written —
    /// `~/.local/share/dsh-rs/reviews`. The layout tests point it at a temp
    /// folder so a test never writes in the real home.
    reviews_dir: PathBuf,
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
    /// Settings task part 3: the engine file this view started and the
    /// moment it started it — the Engine section reads the file's time
    /// against the start to say when a newer engine waits. `None` in the
    /// layout tests, which never start an engine.
    engine_path: Option<PathBuf>,
    engine_started: Option<SystemTime>,
    /// Settings task part 3: whether the settings panel was open at the
    /// last render. The closed → open transition starts the size read and
    /// clears the old values, the open → closed one forgets them.
    settings_panel_open: bool,
    /// Settings task part 3: the folder and log sizes read when the panel
    /// opened, on the background executor. `None` shows "…" until the read
    /// answers; [`ChatView::start_settings_read`] is the only writer.
    settings_storage: Option<settings::StorageInfo>,
    /// Settings task part 3: the engine file's modification time, read
    /// with the sizes — the Engine row compares it with `engine_started`.
    settings_engine_built: Option<SystemTime>,
    /// Settings task part 3: a size read is in flight.
    settings_storage_pending: bool,
    /// Two agents screen (Juan 2026-12-29): whether the read-only screen
    /// over a dsh-pair run is open over the chat column. Esc closes it;
    /// opening the settings closes it, and opening it closes the settings.
    pair_open: bool,
    /// Two agents screen: whether the panel was open at the last render.
    /// The closed → open transition starts the home read and clears the old
    /// data; the open → closed one forgets them, so nothing is read while
    /// the panel is closed.
    pair_panel_open: bool,
    /// Two agents screen: what the screen shows — the phase of the pair
    /// home and, for a run, its screen data — read from ~/dsh-pair-home on
    /// the background executor when the panel opened and then once a second
    /// while it is open. `None` shows "…" until the first read answers;
    /// [`ChatView::start_pair_read`] is the only writer.
    pair_data: Option<pair_view::PairData>,
    /// Two agents screen: the number of the last panel opening — every
    /// open bumps it, so a read of an earlier opening is dropped.
    pair_token: usize,
    /// Two agents screen flow: the goal text box of the idle box, an
    /// editable kit input. Its text survives a failed plan — the goal
    /// stays in the box.
    pair_goal_input: Entity<InputState>,
    /// Two agents screen flow: the folder of the repo the Plan and Start
    /// buttons use. It starts as the folder of the active session (the
    /// SessionChat folder on screen, else the settings folder, else the app
    /// cwd) and changes with the folders-only picker.
    pair_folder: String,
    /// Two agents screen flow: whether the Stop button is asking — the
    /// first click asks, the confirming click stops. Closing the panel or
    /// clicking elsewhere cancels the ask.
    pair_stop_ask: bool,
    /// Two agents screen flow: one error line of a failed spawn (no
    /// binary), in the card; `None` shows none. A Stop that answers
    /// `Ok(false)` shows "could not stop the run" here too.
    pair_spawn_error: Option<String>,
    /// Two agents second run: the goal box of the New goal button, open
    /// over a finished or died run. It deletes nothing; it goes away when
    /// a new plan starts (the phase leaves the run and the died tail) and
    /// when the panel closes, back to the run.
    pair_goal_box_open: bool,
    /// Two agents second run: whether the goal text box is empty — the
    /// Plan button is off then. A change of the box updates it.
    pair_goal_empty: bool,
    /// Two agents second run: a Plan or Start click is pending — the
    /// button is off from the click until the phase changes or an error
    /// comes back.
    pair_action_pending: bool,
    /// Two agents screen flow: the last 10 lines of home/run.log after a
    /// Start whose child ended without writing run.json — the ready card
    /// shows them under the plan list, "no run.log" when empty. A new
    /// Plan or Start click, a phase change in [`ChatView::start_pair_read`]
    /// and the panel closing clear it; it is never written while the
    /// panel is closed or after another opening took the token.
    pair_run_log_tail: Option<Vec<String>>,
    /// Two agents screen flow: the planner ended before it wrote
    /// planning.json — the card says "the planner ended" in one amber
    /// line under the card, like the spawn error. Cleared like
    /// [`ChatView::pair_run_log_tail`].
    pair_planner_ended: bool,
    /// The context detail task: whether the CONTEXT cell's detail block is
    /// open, inside the dock directly above the two cells. A click on the
    /// CONTEXT cell toggles it; closed is the default, and then nothing
    /// looks different from today.
    context_detail_open: bool,
    /// File panel part 1: the file open beside the chat — its path, first
    /// line, content and scroll handle. `None` when the panel is closed;
    /// [`ChatView::open_file`] is the only writer. The panel is not drawn
    /// while the settings panel is open, and a session change closes it.
    file_panel: Option<file_panel::FilePanel>,
    /// File panel part 2: the number of the last panel opening — every
    /// `open_file` bumps it. The follow loop of an opening ends when the
    /// panel is closed or its number is another, so one loop lives per
    /// open file.
    file_panel_token: usize,
    scroller: Entity<MessageScrollerState>,
    textarea: Entity<TextareaState>,
    /// Attachments task (Juan 2026-12-25): the text box's attachments —
    /// images and files that live beside the text, never in it. They ride
    /// the drafts in the stored form (text, blank line, one marker per
    /// attachment), so a session change carries them and another session
    /// never sees them. What clears the text box clears them.
    attachments: Vec<Attachment>,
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
    /// The 2026-12-26 task: the SPEED needle — the analog needle.
    /// `Needle { x, v }` in tok/s; the loop in
    /// [`ChatView::ensure_needle_loop`] advances it toward its target,
    /// and the drawn value adds [`gauge::tremble`] when drawing only.
    needle: gauge::Needle,
    /// The 2026-12-26 task: the needle loop's generation, as
    /// [`ChatView::tick_generation`] has: a superseded loop exits at its
    /// next wake, so at most one loop is ever notifying.
    needle_generation: u64,
    /// The 2026-12-26 task: whether a needle loop is alive. The loop
    /// sets this false as it exits — no loop may be alive while the
    /// needle is still — and [`ChatView::ensure_needle_loop`] sets it
    /// true. The tests read it.
    needle_loop_alive: bool,
    /// The 2026-12-26 task: the needle's last target. A target that
    /// moves while the needle is still starts the loop.
    needle_last_target: f32,
    /// The 2026-12-26 task: when the ignition sweep started — title_status
    /// not-Up -> Up. While it holds, the needle's target is the sweep's
    /// (0 -> 400 -> 0 in [`SWEEP_DURATION`]); a live rate that arrives
    /// during it ends it.
    needle_sweep: Option<Instant>,
    /// The 2026-12-26 task: the number under the needle — with a live
    /// rate the real rate (the target); without one, and during the
    /// sweep, the needle's own `x` rounded, so it goes down with the
    /// needle to 0. Throttled to [`NEEDLE_NUMBER_INTERVAL`]. `None`
    /// reads "—" with no rate yet.
    needle_number: Option<u32>,
    /// The 2026-12-26 task: when the number last changed.
    needle_number_at: Instant,
    /// The 2026-12-26 task: the tremble's clock — `t` in seconds, from
    /// when the view was created.
    needle_epoch: Instant,
    /// The 2026-12-26 task: the needle loop's last wake — the spring
    /// integrates the real elapsed time since it.
    needle_last: Instant,
    /// The 2026-12-26 task: whether the last frame drew the narrow dock —
    /// no motion and no tremble there, `x = target`. [`ChatView::render`]
    /// writes it every frame.
    dock_narrow: bool,
    /// The 2026-12-26 task: the needle's own view — the sibling of this
    /// view under the window's root. `None` in the layout tests, which
    /// open the chat alone: then the gauge draws the needle layers here,
    /// as today. [`main`] sets it when the window opens.
    needle_view: Option<Entity<needle_view::NeedleView>>,
    /// The 2026-12-26 task: whether the last frame drew the needle on
    /// top — [`ChatView::needle_on_top`] — which the needle loop reads to
    /// pick who a tick notifies. [`ChatView::render`] writes it every
    /// frame; it starts false, so the first frame draws the whole gauge.
    needle_on_top_now: bool,
    /// The 2026-12-26 task: the lamp's ask-loop generation, as
    /// [`ChatView::tick_generation`] has: a superseded loop exits at its
    /// next wake.
    pulse_generation: u64,
    /// The 2026-12-26 task: a `session/pulse` request is in flight — the
    /// loop asks one request at a time.
    pulse_in_flight: bool,
    /// The 2026-12-26 task (repaired): when the lamp's cycle started —
    /// [`ChatView::restart_pulse`] sets it to now. The age of "no answer"
    /// counts from the last answer while there is one, and from this start
    /// while there is none; the lamp is Dead when it passes
    /// [`pulse::PULSE_STALE`]. (The first version kept the old ask time
    /// across a new turn, so a turn starting over 6 s after the last
    /// answer of the turn before showed Dead for a moment.)
    pulse_started: Option<Instant>,
    /// The 2026-12-26 task (repaired): the lamp's state at the last wake —
    /// [`ChatView::pulse_wake`] notifies the view only when it changed.
    pulse_last_state: Option<pulse::LampState>,
    /// The 2026-12-26 task: the last `session/pulse` answer and the moment
    /// it arrived — the glow's beat and the age both read it. `None` until
    /// the first answer (or after a session change / idle stop).
    pulse_answer: Option<(pulse::PulseAnswer, Instant)>,
    /// The 2026-12-26 task: whether the lamp has been Dead since its last
    /// Alive — the desktop notification goes once per Dead.
    pulse_dead_notified: bool,
    /// The 2026-12-26 task: the engine process died (`ServerMsg::Died`).
    engine_died: bool,
    /// Title status task (Juan 2026-12-23): the last title-bar read — the
    /// git text of the folder on screen, the graphics cards and the state
    /// of the model server (Juan 2026-12-24). `None` until the first
    /// background read answers; [`ChatView::start_title_status`] is the
    /// only writer.
    title_status: Option<title_status::TitleStatus>,
    /// The yin-yang task (Juan 2026-12-28): the symbol's angle in degrees,
    /// clockwise. It advances while a turn runs — the time comes from the
    /// needle tick — and stops where it is when the work ends. It does not
    /// turn under [`App::reduce_motion`]. The ring and the texts never turn.
    yinyang_angle: f32,
    /// The yin-yang task: when the angle last advanced, so the needle tick
    /// can take the elapsed time. `None` until the first tick.
    yinyang_last: Option<Instant>,
    /// Model control task (Juan 2026-12-24): what the model control in the
    /// text box is doing — starting, stopping, or the last start's or
    /// stop's failure. `None` when idle; [`ChatView::start_model`] and
    /// [`ChatView::stop_model`] are the only writers, and the title status
    /// loop clears an out-of-date failure (Juan 2026-12-25).
    model_action: Option<ModelAction>,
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
    /// The file panel's width preference, in px (file panel part 3);
    /// `None` means the default 45% share of the room. Saved with the
    /// other two preferences when a drag ends or a double click resets it.
    file_panel_width_pref: Option<f32>,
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
    /// The 2026-12-26 task: how many times `render` has run. The needle
    /// task's tests read it to prove a needle tick does not render this
    /// view; only tests read it, so it is allowed dead in a plain build.
    #[allow(dead_code)]
    render_count: u64,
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
        // Two agents screen flow: the goal text box of the idle box.
        let pair_goal_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("The goal…"));

        // The first session: created here, empty, no resume (piece 10 step
        // 4b). Its id has the UUID form the server adopts as the log id.
        let first_id = new_session_id();
        let mut sessions = HashMap::new();
        // Review task: the review diffs' folder; the layout tests override
        // it so a test never writes in the real home.
        let reviews_dir = std::env::home_dir()
            .map(|home| home.join(".local/share/dsh-rs/reviews"))
            .unwrap_or_default();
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
        // Two agents screen flow: the repo folder starts as the folder of
        // the active session (the SessionChat folder on screen, else the
        // settings folder, else the app cwd).
        let pair_folder = first
            .folder
            .clone()
            .or_else(|| settings.folder.clone())
            .unwrap_or_else(|| cwd.clone());
        sessions.insert(first_id.clone(), first);

        let mut view = Self {
            sessions,
            active: Some(first_id),
            root_focus: cx.focus_handle(),
            rows: Vec::new(),
            // The 2026-12-26 task: the virtualized sidebar list — empty
            // until the first `session/list` fills it. The sentinel width
            // makes the first frame remeasure once, like the transcript's
            // reading width.
            sidebar_list_state: ListState::new(0, ListAlignment::Top, SIDEBAR_LIST_OVERDRAW),
            sidebar_items: Vec::new(),
            rendered_sidebar_width: -1.,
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
            reviews_dir,
            // Settings task part 1: the new-session effort comes from the
            // settings; `main` overrides it with `--effort` when given.
            default_effort: settings.effort.clone(),
            settings,
            settings_open: false,
            // Settings task part 3: no engine started in this view (the
            // layout tests build it without one) and no sizes read yet.
            engine_path: None,
            engine_started: None,
            settings_panel_open: false,
            settings_storage: None,
            settings_engine_built: None,
            settings_storage_pending: false,
            // Two agents screen: the panel starts closed.
            pair_open: false,
            pair_panel_open: false,
            pair_data: None,
            pair_token: 0,
            // Two agents screen flow: the goal box starts empty, the folder
            // as computed above, no Stop ask and no spawn error. The clone
            // is the subscription's handle: Entity is a cheap handle.
            pair_goal_input: pair_goal_input.clone(),
            pair_folder,
            pair_stop_ask: false,
            pair_spawn_error: None,
            // Two agents second run: the goal box closed, the goal empty
            // and no click pending.
            pair_goal_box_open: false,
            pair_goal_empty: true,
            pair_action_pending: false,
            pair_run_log_tail: None,
            pair_planner_ended: false,
            // The context detail task: the detail block starts closed.
            context_detail_open: false,
            // File panel part 1: the panel starts closed.
            file_panel: None,
            // File panel part 2: no opening has taken a number yet.
            file_panel_token: 0,
            scroller,
            textarea: textarea.clone(),
            // Attachments task: the box starts without attachments.
            attachments: Vec::new(),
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
            // The 2026-12-26 task: the needle rests at 0 with no rate yet
            // (the number reads "—"), no loop alive, no sweep.
            needle: gauge::Needle::new(),
            needle_generation: 0,
            needle_loop_alive: false,
            needle_last_target: 0.0,
            needle_sweep: None,
            needle_number: None,
            needle_number_at: Instant::now(),
            needle_epoch: Instant::now(),
            needle_last: Instant::now(),
            dock_narrow: false,
            // The 2026-12-26 task: no sibling view yet — the gauge draws
            // the needle layers here; `main` sets the sibling when the
            // window opens.
            needle_view: None,
            needle_on_top_now: false,
            // The 2026-12-26 task: the lamp starts dark — no turn runs
            // until a prompt goes, and the ask loop starts with it.
            pulse_generation: 0,
            pulse_in_flight: false,
            pulse_started: None,
            pulse_last_state: None,
            pulse_answer: None,
            pulse_dead_notified: false,
            engine_died: false,
            // Title status task: empty until the first read answers; the
            // tests never start the reads (only `main` calls
            // `start_title_status`).
            title_status: None,
            // The yin-yang task: the symbol starts still at angle 0; the
            // needle tick advances it while a turn runs.
            yinyang_angle: 0.0,
            yinyang_last: None,
            // Model control task: idle until the user starts or stops.
            model_action: None,
            // ASK-resume bug fix: no draft stored for a resume yet.
            ask_draft: None,
            bounds_probe,
            text_probe: Rc::new(RefCell::new(HashMap::new())),
            theme_dir: theme::default_theme_dir(),
            // Sidebar task step 3: the draggable widths come from the saved
            // layout; a missing or corrupt file leaves the defaults.
            reading_width_pref: layout.reading_width,
            sidebar_width_pref: layout.sidebar_width,
            file_panel_width_pref: layout.file_panel_width,
            width_drag: None,
            width_hover: None,
            // Sentinel: the first frame always "changes" the width so the
            // transcript remeasures once after the first items load.
            rendered_reading_width: -1.,
            render_count: 0,
        };

        // Input events: Enter sends (submit_on_enter means a plain Enter
        // emits PressEnter without inserting a newline; Shift+Enter inserts
        // one and emits with shift: true), any change re-renders the button.
        cx.subscribe_in(&textarea, window, {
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
                        // Attachments task (Juan 2026-12-25): Enter reads
                        // the box's text with the attachments' markers —
                        // the stored form; the markers ride the message.
                        let text = this.composer_stored(cx);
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

        // Two agents second run: every edit of the goal box updates
        // `pair_goal_empty` and repaints, so the Plan button is off exactly
        // while the goal is empty.
        cx.subscribe_in(&pair_goal_input, window, {
            move |this: &mut ChatView, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.pair_goal_empty = this.pair_goal_input.read(cx).value().is_empty();
                    cx.notify();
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

    /// The 2026-12-26 task (repaired): restart the lamp for a new cycle —
    /// called where a turn starts to run and at the end of
    /// [`ChatView::activate`]. It clears the answer and the in-flight mark,
    /// sets the start time to now (the age of "no answer" counts from it
    /// while there is no answer — the first version kept the old answer or
    /// the old ask time, so a new turn showed Dead for a moment) and
    /// raises the generation, so an earlier cycle's loop exits at its next
    /// wake (the generation works as [`ChatView::ensure_tick`]'s). Then,
    /// if the active session runs — returning to a session that runs must
    /// not leave no loop asking — it asks at once and every
    /// [`pulse::PULSE_INTERVAL`]. [`ChatView::stop_pulse_loop`] retires
    /// the loop when the session does not run or the engine died.
    fn restart_pulse(&mut self, cx: &mut Context<Self>) {
        self.pulse_answer = None;
        self.pulse_in_flight = false;
        self.pulse_started = Some(Instant::now());
        self.pulse_last_state = None;
        self.pulse_generation += 1;
        if !self.active_running() {
            return;
        }
        self.pulse_ask();
        let generation = self.pulse_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(pulse::PULSE_INTERVAL).await;
                let keep = this
                    .update(cx, |view, cx| view.pulse_wake(generation, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// One `session/pulse` ask for the active session: the in-flight mark
    /// and the pending request. The generation rides along, so an answer
    /// of an older generation or of another session is dropped where the
    /// answer arrives.
    fn pulse_ask(&mut self) {
        self.pulse_in_flight = true;
        if let Some(client) = &self.client {
            if let Some(session) = self.active.clone() {
                let id = client.request("session/pulse", json!({ "sessionId": session }));
                let generation = self.pulse_generation;
                self.pending_requests.insert(id, PendingRequest::Pulse { session, generation });
            }
        }
    }

    /// Retire the lamp's ask loop: the session does not run, or the engine
    /// died. Any in-flight ask exits at its next wake; its answer, when it
    /// comes, feeds the lamp as any answer does.
    fn stop_pulse_loop(&mut self) {
        self.pulse_generation += 1;
    }

    /// One wake of the lamp's ask loop: while the generation is current
    /// and the active session runs, ask `session/pulse` — one request at a
    /// time — then note the lamp's state. The 2026-12-26 repair: a hung
    /// engine sends nothing, so the answer path never runs for NoAnswer —
    /// every wake calls [`ChatView::pulse_note_dead`] and notifies the
    /// view when the state changed. Returns false when the loop must exit:
    /// superseded, or the session no longer runs.
    fn pulse_wake(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if self.pulse_generation != generation || self.engine_died {
            return false;
        }
        if !self.active_running() {
            return false;
        }
        if !self.pulse_in_flight {
            self.pulse_ask();
        }
        let state = self.pulse_state();
        let changed = self.pulse_last_state != Some(state);
        self.pulse_last_state = Some(state);
        self.pulse_note_dead(state, cx);
        if changed {
            cx.notify();
        }
        true
    }

    /// The 2026-12-26 task (repaired): the lamp's time inputs — the last
    /// answer and its age. The age of "no answer" counts from the last
    /// answer while there is one, and from the cycle's start time
    /// ([`ChatView::restart_pulse`]) while there is none.
    fn pulse_answer_age(&self) -> (Option<&pulse::PulseAnswer>, Option<Duration>) {
        let (answer, at) = match &self.pulse_answer {
            Some(pair) => (Some(&pair.0), Some(pair.1)),
            None => (None, None),
        };
        let age = match at {
            Some(at) => Some(at.elapsed()),
            None => self.pulse_started.map(|start| start.elapsed()),
        };
        (answer, age)
    }

    /// The 2026-12-26 task: the lamp's state right now — the last answer,
    /// its age, the model server's state, the approval wait and the
    /// engine's death become one of the states ([`pulse::lamp_state`]).
    /// The 2026-12-26 task: then Failed — no turn runs and the session on
    /// screen's last turn ended with an error: [`pulse::LampState::Idle`]
    /// becomes [`pulse::LampState::Failed`] on the session's own flag. It
    /// belongs to the session on screen — changing session shows that
    /// session's own state — and it ends when the next turn starts: a
    /// running turn never reaches the promotion, and `turn/start` clears
    /// the flag.
    fn pulse_state(&self) -> pulse::LampState {
        let (answer, age) = self.pulse_answer_age();
        let model = self
            .title_status
            .as_ref()
            .map(|status| &status.model);
        let approval_waits = self
            .active_chat()
            .is_some_and(|chat| chat.state.waiting_for_approval());
        let state =
            pulse::lamp_state(answer, age, self.active_running(), model, approval_waits, self.engine_died);
        if state == pulse::LampState::Idle
            && self
                .active_chat()
                .is_some_and(|chat| chat.state.last_turn_failed)
        {
            return pulse::LampState::Failed;
        }
        state
    }

    /// The 2026-12-26 task: the error text Failed's sentence carries — the
    /// first line of the error that ended the last turn. It comes from the
    /// transcript's own line: turn/end pushed "error: <message>" as a
    /// muted notice (state.rs), so the view reads that notice back — the
    /// last one, backwards — and takes its first line. A session opened
    /// from its log folds the same events, so the line reads the same
    /// wherever the session was opened. `None` when the transcript holds
    /// no error notice; [`pulse::failed_sentence`] then stands alone.
    fn failed_error_line(&self) -> Option<String> {
        let text = self.active_chat()?.state.items.iter().rev().find_map(|item| {
            (item.kind == ItemKind::Notice && item.text.starts_with("error"))
                .then_some(item.text.as_str())
        })?;
        let rest = text.strip_prefix("error:").map(str::trim).unwrap_or("");
        Some(rest.lines().next().unwrap_or("").to_string())
    }

    /// The 2026-12-26 task: note the lamp's state after every answer and
    /// event — the beat's bookkeeping. Alive clears the Dead flag (so a
    /// later Dead notifies again); a state that became Dead notifies once
    /// through [`ChatView::notify`], with the lamp's own sentence.
    fn pulse_note_dead(&mut self, state: pulse::LampState, cx: &mut Context<Self>) {
        if state == pulse::LampState::Alive {
            self.pulse_dead_notified = false;
            return;
        }
        if !matches!(state, pulse::LampState::Dead(_)) || self.pulse_dead_notified {
            return;
        }
        self.pulse_dead_notified = true;
        let (answer, age) = self.pulse_answer_age();
        // Failed never reaches here — the failed turn already has its
        // notification — so the error line is `None`.
        let sentence = pulse::lamp_tooltip(&state, answer, age, None);
        self.notify(NotifyEvent::LampDead { sentence }, cx);
    }

    /// The 2026-12-26 task: start the needle loop — one loop on
    /// `cx.background_executor().timer(NEEDLE_TICK)` that advances the
    /// needle and calls `cx.notify()`, with a generation as
    /// [`ChatView::ensure_tick`] has: a superseded loop exits at its next
    /// wake, so at most one loop is ever notifying. It starts when a turn
    /// starts, when the target changes or with the sweep; it exits when
    /// there is no live rate, no sweep and the needle is still — `abs(
    /// target - x) < 0.3` and `abs(v) < 0.5` — also while a turn runs;
    /// the next delta starts it again. Then `x = target, v = 0`. No loop
    /// may be alive while the needle is still.
    fn ensure_needle_loop(&mut self, cx: &mut Context<Self>) {
        self.needle_generation += 1;
        self.needle_loop_alive = true;
        // The yin-yang task: the loop's first tick starts the angle's time
        // from here, so a restart after idle cannot jump the symbol.
        self.yinyang_last = None;
        let generation = self.needle_generation;
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(NEEDLE_TICK).await;
                let keep = this
                    .update(cx, |view, cx| view.needle_tick(generation, cx))
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// One wake of the needle loop: advance the needle toward its target
    /// over the real elapsed time with the mode's spring — Sweep while
    /// the ignition sweep runs, else Writing with a live rate, else Rest
    /// — refresh the number, and tell whether the loop must keep running.
    /// `false` — the loop exits — when its generation went stale, or when
    /// there is no live rate, no sweep and the needle is still:
    /// `abs(target - x) < 0.3` and `abs(v) < 0.5` — also while a turn
    /// runs; the next delta starts it again. Then `x = target, v = 0` and
    /// no loop is left alive.
    fn needle_tick(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.needle_generation {
            // Stopped, or superseded by a newer loop.
            return false;
        }
        let now = Instant::now();
        let target = self.needle_target(now);
        // The 2026-12-26 task: the mode picks the spring — Sweep while
        // the ignition sweep runs, else Writing with a live rate, else
        // Rest.
        let mode = if self.needle_sweep.is_some() {
            gauge::NeedleMode::Sweep
        } else if self.active_live_rate(now).is_some() {
            gauge::NeedleMode::Writing
        } else {
            gauge::NeedleMode::Rest
        };
        // `App::reduce_motion()` or the narrow dock: no motion — `x =
        // target`, no spring.
        if cx.reduce_motion() || self.dock_narrow {
            self.needle.x = target;
            self.needle.v = 0.0;
        } else {
            let elapsed = now
                .checked_duration_since(self.needle_last)
                .unwrap_or_default();
            self.needle.advance(target, elapsed, mode);
        }
        self.needle_last = now;
        self.needle_last_target = target;
        // The yin-yang task (Juan 2026-12-28): the symbol's angle takes its
        // time from this tick — no timer or animation of its own. It advances
        // while a turn runs and motion is on, and stops where it is when the
        // work ends or under reduce motion. The ring and the texts never turn.
        let yin_elapsed = self
            .yinyang_last
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.yinyang_last = Some(now);
        let yin_running = self.active_running();
        let yin_motion = !cx.reduce_motion();
        self.yinyang_angle =
            yinyang::advance_angle(self.yinyang_angle, yin_elapsed, yin_running, yin_motion);
        let still = self.active_live_rate(now).is_none()
            && self.needle_sweep.is_none()
            && (target - self.needle.x).abs() < 0.3
            && self.needle.v.abs() < 0.5;
        if still {
            self.needle.x = target;
            self.needle.v = 0.0;
            self.needle_loop_alive = false;
        }
        self.refresh_needle_number(now, still);
        // The 2026-12-26 task: the needle rides its own view while it is
        // on top — the tick pushes the drawn values to that view and
        // notifies it, so the window behind (ChatView, cached) is reused
        // and one tick redraws only the needle. Off the top, ChatView
        // draws the whole gauge and the tick notifies it, exactly as
        // today.
        if self.needle_on_top_now {
            if let Some(needle) = self.needle_view.clone() {
                let (x, number) = (self.needle.x, self.needle_number);
                let live = self.active_live_rate(now);
                let tremble_amp = if cx.reduce_motion() {
                    0.0
                } else {
                    gauge::tremble_amplitude(live)
                };
                let tremble_t = self.needle_epoch.elapsed().as_secs_f32();
                // The yin-yang task: the tick pushes the angle it just
                // advanced, so the sibling draws the symbol turning —
                // ChatView, cached behind, never renders for it.
                let yin_angle = self.yinyang_angle;
                needle.update(cx, move |n, cx| {
                    n.x = x;
                    n.number = number;
                    n.tremble_amp = tremble_amp;
                    n.tremble_t = tremble_t;
                    n.yinyang_angle = yin_angle;
                    cx.notify();
                });
            }
        } else {
            cx.notify();
        }
        !still
    }

    /// The 2026-12-26 task: the needle's target in tok/s — the sweep,
    /// else the live rate, else 0. The last finished step's rate is no
    /// longer a target: while the model is not writing the target is 0
    /// and the number shows 0 ("—" only while the session has no rate
    /// yet). The ignition sweep, when it runs, replaces the target: its
    /// target goes 0 -> 400 -> 0 in [`SWEEP_DURATION`], and a live rate
    /// that arrives during it ends it.
    fn needle_target(&mut self, now: Instant) -> f32 {
        // A live rate that arrives during the sweep ends it; so does its
        // 1.2 s.
        if let Some(start) = self.needle_sweep {
            let live = self.active_live_rate(now);
            if live.is_some() || now.duration_since(start) >= SWEEP_DURATION {
                self.needle_sweep = None;
            }
        }
        if let Some(start) = self.needle_sweep {
            return sweep_target(now.duration_since(start).as_secs_f32());
        }
        let Some(chat) = self.active_chat() else {
            return 0.0;
        };
        chat.state.live_rate(now).unwrap_or(0.0)
    }

    /// The active session's live rate at `now` — `None` with no session.
    fn active_live_rate(&self, now: Instant) -> Option<f32> {
        self.active_chat()?.state.live_rate(now)
    }

    /// The 2026-12-26 task: after a session event that can move the
    /// needle's target. The loop starts when a turn starts, when the
    /// target changes or with the sweep; it exits itself when there is no
    /// live rate, no sweep and the needle is still — also while a turn
    /// runs — so the next delta starts it again and no loop is left alive
    /// while the needle is still.
    fn refresh_needle(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let target = self.needle_target(now);
        let target_moved = (target - self.needle_last_target).abs() > f32::EPSILON;
        self.needle_last_target = target;
        if self.needle_loop_alive {
            return;
        }
        if self.active_running() || self.needle_sweep.is_some() || target_moved {
            self.ensure_needle_loop(cx);
        }
    }

    /// The 2026-12-26 task: the number under the needle — with a live
    /// rate, the real rate (the target), as today; without one, and
    /// during the sweep, the needle's own `x`, rounded and without the
    /// tremble, so the number goes down with the needle to 0. It changes
    /// at most [`NEEDLE_NUMBER_INTERVAL`] (5 times a second); with no
    /// rate yet it reads "—" (`None`). `force` writes it now whatever
    /// the throttle — the loop's exit and a session's opening do.
    fn refresh_needle_number(&mut self, now: Instant, force: bool) {
        if !force && now.duration_since(self.needle_number_at) < NEEDLE_NUMBER_INTERVAL {
            return;
        }
        self.needle_number_at = now;
        // With no rate yet — no live rate and no finished step — the
        // number reads "—".
        let has_rate = self
            .active_chat()
            .is_some_and(|chat| {
                chat.state.live_rate(now).is_some() || chat.state.tok_per_s.is_some()
            });
        self.needle_number = if !has_rate {
            None
        } else if let Some(live) = self.active_live_rate(now) {
            // Writing: the real rate — the target — as today.
            Some(live.round().max(0.0) as u32)
        } else {
            // No live rate — the needle falls (or the sweep runs): the
            // number follows its own `x`, rounded, down to 0.
            Some(self.needle.x.round().max(0.0) as u32)
        };
    }

    /// The 2026-12-26 task: the ignition sweep's trigger. When
    /// title_status goes from a state that is not Up to Up — and it is
    /// not the first read since the window opened — the needle's target
    /// goes 0 -> 400 -> 0 in 1.2 s. The title status loop and the
    /// start/stop's [`ChatView::store_model_state`] both call this
    /// before they write `title_status.model`.
    fn note_model_state(&mut self, model: &title_status::ModelState, cx: &mut Context<Self>) {
        let up = matches!(model, title_status::ModelState::Up { .. });
        let was_up = self
            .title_status
            .as_ref()
            .is_some_and(|status| matches!(status.model, title_status::ModelState::Up { .. }));
        // The first read since the window opened sets the baseline: the
        // window simply opens with the model up — no ignition to show.
        let first_read = self.title_status.is_none();
        if up && !was_up && !first_read {
            self.start_needle_sweep(cx);
        }
    }

    /// The 2026-12-26 task: start the ignition sweep — the needle's
    /// target goes 0 -> 400 -> 0 in [`SWEEP_DURATION`], then it follows
    /// its own target. A live rate that arrives during it ends it.
    fn start_needle_sweep(&mut self, cx: &mut Context<Self>) {
        self.needle_sweep = Some(Instant::now());
        self.ensure_needle_loop(cx);
    }

    /// The 2026-12-26 task: whether the needle rides its own view — true
    /// only when the wide dock's gauge is on screen and nothing can cover
    /// it. False: no sibling view (the layout tests open the chat alone),
    /// the narrow dock (no gauge), an empty session (no dock), or anything
    /// drawn over the gauge — the settings panel, the row tooltip, the
    /// context detail, the file panel or the `@`/`/` popup. The component
    /// menus (the sidebar rows', the composer's) anchor to their buttons,
    /// away from the dock's right edge where the gauge stands, and the app
    /// has no dialogs; neither can reach the gauge.
    fn needle_on_top(&self) -> bool {
        self.needle_view.is_some()
            && !self.dock_narrow
            && !self.active_items().is_empty()
            && !self.settings_open
            && self.row_tooltip.is_none()
            && !self.context_detail_open
            && self.file_panel.is_none()
            && !self.popup.is_open()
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
    /// state of the folder on screen, the graphics cards and the state of
    /// the model server, and once at once. The loop wakes every second
    /// (TICK_INTERVAL) and asks [`title_status::should_read`] whether to
    /// read: at once when the window just became active, else when
    /// TITLE_STATUS_INTERVAL passed since the end of the last read and
    /// the window is active or any session runs — so the graphics card's
    /// figures stay current while a turn runs, also with another window
    /// active (Juan 2026-12-25). All three commands run on background
    /// threads via [`BackgroundExecutor::spawn`], never on the main
    /// thread; the result is stored and `cx.notify()` fires only when it
    /// changed. After every read of the model a [`ModelAction::Failed`]
    /// whose kept state moved on is cleared and the view notifies
    /// (Juan 2026-12-25). The loop exits when the view goes away.
    fn start_title_status(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let mut last: Option<title_status::TitleStatus> = None;
            let mut last_read = Instant::now();
            let mut was_active = false;
            let mut first = true;
            loop {
                if !first {
                    cx.background_executor().timer(TICK_INTERVAL).await;
                }
                let handle = match this.update(cx, |view, _| view.window_handle) {
                    Ok(handle) => handle,
                    Err(_) => return,
                };
                let active = cx
                    .update_window(handle, |_, window, _| window.is_window_active())
                    .unwrap_or(false);
                let running = match this.update(cx, |view, _| {
                    view.sessions.values().any(|chat| chat.running)
                }) {
                    Ok(running) => running,
                    Err(_) => return,
                };
                // The first read runs at once, without the active check.
                let read = first
                    || title_status::should_read(
                        active,
                        was_active,
                        running,
                        last_read.elapsed(),
                        TITLE_STATUS_INTERVAL,
                    );
                was_active = active;
                first = false;
                if !read {
                    // No read: nothing more, no notify.
                    continue;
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
                let model = cx
                    .background_executor()
                    .spawn(async move { title_status::model_state() })
                    .await;
                // The yin-yang task (Juan 2026-12-28): the tensor-mode
                // engine's port is read in the background with the model
                // state — never on the UI thread.
                let separate = cx
                    .background_executor()
                    .spawn(async move { title_status::engine_apart() })
                    .await;
                // The read ends here: since_last counts from this end.
                last_read = Instant::now();
                let status = title_status::TitleStatus {
                    git,
                    gpus,
                    model,
                    separate,
                };
                // A failure out of date is cleared after every read of
                // the model (Juan 2026-12-25): the fresh state differs
                // from the one the failure keeps, so the error no longer
                // stands and the control follows reality. This comes
                // before the `last == status` check below, which would
                // skip the rest — the failure can be out of date while
                // nothing else moved.
                let _ = this.update(cx, |view, cx| {
                    if failed_is_out_of_date(&view.model_action, &status.model) {
                        view.model_action = None;
                        cx.notify();
                    }
                });
                if last.as_ref() == Some(&status) {
                    continue;
                }
                last = Some(status.clone());
                let _ = this.update(cx, |view, cx| {
                    // The 2026-12-26 task: the ignition sweep — the model
                    // state going not-Up -> Up (not on the first read since
                    // the window opened) sweeps the needle.
                    view.note_model_state(&status.model, cx);
                    view.title_status = Some(status);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Model control task (Juan 2026-12-24): start the model with
    /// `engine`. Does nothing while an action is already under way; a
    /// [`ModelAction::Failed`] never blocks — the new action replaces it
    /// (Juan 2026-12-25). The blocking [`model_control::start`] runs on
    /// the background executor, never on the main thread; when it ends
    /// the view asks
    /// [`title_status::model_state`] once at once, stores it, clears the
    /// action or keeps it as [`ModelAction::Failed`], and notifies. While
    /// the action is [`ModelAction::Starting`] a 1 Hz tick moves the
    /// seconds.
    fn start_model(&mut self, engine: Engine, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        self.model_action = Some(ModelAction::Starting(engine, Instant::now()));
        cx.notify();
        self.ensure_model_tick(cx);
        let script = engine.script();
        let log = model_control::start_log();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    model_control::start(&script, &log, model_control::START_LIMIT)
                })
                .await;
            let model = cx
                .background_executor()
                .spawn(async move { title_status::model_state() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = model.clone();
                view.store_model_state(model, cx);
                view.model_action = match result {
                    Ok(()) => None,
                    Err(error) => Some(ModelAction::Failed {
                        kind: FailedKind::Start,
                        error,
                        state,
                    }),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Model control task: stop the model with `$HOME/bin/chao`. Does
    /// nothing while an action is under way — a [`ModelAction::Failed`]
    /// never blocks — or while any session is running or waiting for an
    /// approval: the model serves those. The
    /// blocking [`model_control::stop`] runs on the background executor;
    /// when it ends the view asks [`title_status::model_state`] once at
    /// once, stores it, clears the action or keeps it as
    /// [`ModelAction::Failed`], and notifies.
    fn stop_model(&mut self, cx: &mut Context<Self>) {
        if action_under_way(&self.model_action) {
            return;
        }
        if self
            .sessions
            .values()
            .any(|chat| chat.running || chat.state.waiting_for_approval())
        {
            return;
        }
        self.model_action = Some(ModelAction::Stopping);
        cx.notify();
        let script = model_control::chao_script();
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { model_control::stop(&script) })
                .await;
            let model = cx
                .background_executor()
                .spawn(async move { title_status::model_state() })
                .await;
            let _ = this.update(cx, |view, cx| {
                let state = model.clone();
                view.store_model_state(model, cx);
                view.model_action = match result {
                    Ok(()) => None,
                    Err(error) => Some(ModelAction::Failed {
                        kind: FailedKind::Stop,
                        error,
                        state,
                    }),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Store a fresh [`title_status::ModelState`] from a start's or stop's
    /// end. The title status loop also writes `title_status.model` every
    /// five seconds; this writes it at once, so the control reflects the
    /// change without waiting for the next loop.
    fn store_model_state(&mut self, model: title_status::ModelState, cx: &mut Context<Self>) {
        // The 2026-12-26 task: the ignition sweep — a start's or stop's end
        // moving the model state not-Up -> Up sweeps the needle (there is
        // no first read here: `title_status` holds one).
        if self.title_status.is_some() {
            self.note_model_state(&model, cx);
        }
        if let Some(status) = &mut self.title_status {
            status.model = model;
        }
    }

    /// Model control task: the 1 Hz tick that moves the "Starting… N s"
    /// seconds. It exists only while the action is
    /// [`ModelAction::Starting`]; at its next wake a tick whose action is
    /// no longer Starting — or whose view is gone — exits, so at most one
    /// tick is ever notifying.
    fn ensure_model_tick(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.model_action, Some(ModelAction::Starting(..))) {
            return;
        }
        cx.spawn(async move |this, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(TICK_INTERVAL).await;
                let keep = this
                    .update(cx, |view, cx| {
                        if matches!(view.model_action, Some(ModelAction::Starting(..))) {
                            cx.notify();
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    return;
                }
            }
        })
        .detach();
    }

    /// Settings task part 3: read the data folder sizes and the engine
    /// file's time on the background executor — never on the UI thread.
    /// When the read answers the view stores it and redraws; until then
    /// the panel shows "…". Only the real app calls it: the layout tests
    /// never start an engine and keep the "…".
    fn start_settings_read(&mut self, cx: &mut Context<Self>) {
        if self.settings_storage_pending {
            return;
        }
        self.settings_storage_pending = true;
        let engine_path = self.engine_path.clone();
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let (storage, built) = cx
                .background_executor()
                .spawn(async move {
                    let storage = match settings::real_paths() {
                        Some((data_dir, log_path)) => {
                            settings::storage_info(&data_dir, &log_path)
                        }
                        None => settings::StorageInfo::default(),
                    };
                    let built = engine_path.and_then(|path| {
                        std::fs::metadata(&path)
                            .ok()
                            .and_then(|meta| meta.modified().ok())
                    });
                    (storage, built)
                })
                .await;
            let _ = weak.update(cx, |view, cx| {
                view.settings_storage_pending = false;
                view.settings_storage = Some(storage);
                view.settings_engine_built = built;
                cx.notify();
            });
        })
        .detach();
    }

    /// Two agents screen (Juan 2026-12-29): read ~/dsh-pair-home on the
    /// background executor when the panel opened, then once a second while
    /// it is open; while it is closed nothing is read. A read that arrives
    /// after the panel closed — or after another opening took its number —
    /// is dropped.
    fn start_pair_read(&mut self, cx: &mut Context<Self>) {
        let token = self.pair_token;
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            loop {
                // Once a second while the panel is open; the loop ends the
                // moment it closed.
                match weak.update(cx, |view, _| view.pair_open) {
                    Ok(true) => {}
                    _ => return,
                }
                let data = cx
                    .background_executor()
                    .spawn(async { pair_view::read_pair(&pair_home()) })
                    .await;
                let keep = weak.update(cx, |view, cx| {
                    if view.pair_open && view.pair_token == token {
                        // A phase change turns the Plan and Start buttons
                        // back on, clears the ended-child lines, and the
                        // goal box goes away when a new plan starts — any
                        // phase that is not the run or the died tail.
                        if view
                            .pair_data
                            .as_ref()
                            .is_some_and(|old| old.phase != data.phase)
                        {
                            view.pair_action_pending = false;
                            view.pair_run_log_tail = None;
                            view.pair_planner_ended = false;
                            if !matches!(
                                data.phase,
                                pair_run::Phase::Run | pair_run::Phase::Died { .. }
                            ) {
                                view.pair_goal_box_open = false;
                            }
                        }
                        view.pair_data = Some(data);
                        cx.notify();
                        true
                    } else {
                        // The panel closed or another opening took over:
                        // this read is dropped.
                        false
                    }
                });
                match keep {
                    Ok(true) => {}
                    _ => return,
                }
                cx.background_executor().timer(TICK_INTERVAL).await;
            }
        })
        .detach();
    }

    /// Two agents screen flow: the Plan button — `dsh-pair plan --repo
    /// FOLDER GOAL` in a session of its own (the spawn is pair_launch's).
    /// The goal rides from the text box; a spawn failure (no binary) is one
    /// error line in the card and the goal stays in the box. The click
    /// works once: the button is off from the click until the phase
    /// changes or an error comes back, and it is off while the goal is
    /// empty. Whenever the child ends the Plan button is on again — a
    /// failed plan writes planning.json and the phase stays Failed, so the
    /// read loop's phase-change branch never fires; when the planner ended
    /// before it wrote planning.json the card also says "the planner
    /// ended".
    fn pair_plan(&mut self, cx: &mut Context<Self>) {
        let goal = self.pair_goal_input.read(cx).value().to_string();
        if goal.is_empty() || self.pair_action_pending {
            return;
        }
        self.pair_spawn_error = None;
        self.pair_action_pending = true;
        self.pair_run_log_tail = None;
        self.pair_planner_ended = false;
        let token = self.pair_token;
        let home = pair_home();
        let repo = std::path::PathBuf::from(self.pair_folder.clone());
        let bin = cli::resolve_pair();
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { pair_launch::start_plan(&bin, &home, &repo, &goal) })
                .await;
            let (spawn_err, rx) = match result {
                Ok(rx) => (None, Some(rx)),
                Err(e) => (Some(e), None),
            };
            // Block on the receipt — the child's exit — on the background
            // executor, never on the UI thread.
            let ended = match rx {
                Some(rx) => cx
                    .background_executor()
                    .spawn(async move { rx.recv().ok() })
                    .await,
                None => None,
            };
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                // The panel closed or another opening took the token:
                // the receipt is dropped.
                if !view.pair_open || view.pair_token != token {
                    return;
                }
                match spawn_err {
                    Some(e) => {
                        view.pair_spawn_error = Some(e);
                        // An error came back: the button is on again.
                        view.pair_action_pending = false;
                    }
                    None => {
                        // Any receipt — the child ended whether it wrote
                        // planning.json or not — turns Plan back on; the
                        // amber line shows only when it ended without
                        // writing the file.
                        let (button_on, ended_line) = pair_receipt_flags(ended);
                        if button_on {
                            view.pair_action_pending = false;
                        }
                        if ended_line {
                            view.pair_planner_ended = true;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Two agents screen flow: the Start button of the ready card —
    /// `dsh-pair run --repo FOLDER` in a session of its own, its output in
    /// the home's run.log. A spawn failure is one error line in the card.
    /// The click works once: the button is off from the click until the
    /// phase changes or an error comes back. Whenever the child ends the
    /// Start button is on again; when the run ended before it wrote
    /// run.json the ready card also shows the last 10 lines of run.log
    /// under the plan list.
    fn pair_start(&mut self, cx: &mut Context<Self>) {
        if self.pair_action_pending {
            return;
        }
        self.pair_spawn_error = None;
        self.pair_action_pending = true;
        self.pair_run_log_tail = None;
        self.pair_planner_ended = false;
        let token = self.pair_token;
        let home = pair_home();
        let repo = std::path::PathBuf::from(self.pair_folder.clone());
        let bin = cli::resolve_pair();
        let log = home.join("run.log");
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { pair_launch::start_run(&bin, &home, &repo) })
                .await;
            let (spawn_err, rx) = match result {
                Ok(rx) => (None, Some(rx)),
                Err(e) => (Some(e), None),
            };
            // Block on the receipt — the child's exit — on the background
            // executor, never on the UI thread; when the child ended
            // without writing run.json, read the last 10 lines of run.log
            // there too.
            let (ended, tail) = match rx {
                Some(rx) => cx
                    .background_executor()
                    .spawn(async move {
                        let ended = rx.recv().ok();
                        let tail = if ended == Some(true) {
                            std::fs::read_to_string(&log)
                                .ok()
                                .map(|text| pair_run::log_tail(&text, 10))
                        } else {
                            None
                        };
                        (ended, tail)
                    })
                    .await,
                None => (None, None),
            };
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                // The panel closed or another opening took the token:
                // the receipt is dropped.
                if !view.pair_open || view.pair_token != token {
                    return;
                }
                match spawn_err {
                    Some(e) => {
                        view.pair_spawn_error = Some(e);
                        // An error came back: the button is on again.
                        view.pair_action_pending = false;
                    }
                    None => {
                        // Any receipt — the child ended whether it wrote
                        // run.json or not — turns Start back on; the last
                        // lines of run.log show only when it ended without
                        // writing the file.
                        let (button_on, ended_line) = pair_receipt_flags(ended);
                        if button_on {
                            view.pair_action_pending = false;
                        }
                        if ended_line {
                            view.pair_run_log_tail = Some(tail.unwrap_or_default());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Two agents second run: the New goal button of a finished or died
    /// run — the goal box opens over that run and deletes nothing. It goes
    /// away when a new plan starts (the read loop clears it when the phase
    /// leaves the run) and when the panel closes, back to the run.
    fn pair_new_goal(&mut self, cx: &mut Context<Self>) {
        self.pair_goal_box_open = true;
        cx.notify();
    }

    /// Two agents screen flow: the Discard button — removes plan.json and
    /// planning.json from the home and returns to the idle box (the next
    /// read shows it; the read here forces it at once).
    fn pair_discard(&mut self, cx: &mut Context<Self>) {
        self.pair_spawn_error = None;
        let home = pair_home();
        let token = self.pair_token;
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let home2 = home.clone();
            let result = cx
                .background_executor()
                .spawn(async move { pair_launch::discard(&home2) })
                .await;
            let data = cx
                .background_executor()
                .spawn(async move { pair_view::read_pair(&home) })
                .await;
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                if view.pair_open && view.pair_token == token {
                    if let Err(e) = result {
                        view.pair_spawn_error = Some(e);
                    }
                    view.pair_data = Some(data);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Two agents screen flow: the Stop button of a running run. The first
    /// click asks — the button becomes a confirmation; the confirming click
    /// stops (pair_launch reads the pid from run.json, checks /proc comm and
    /// sends SIGTERM to the process group only for dsh-pair). Closing the
    /// panel or clicking elsewhere cancels the ask. When the stop answers
    /// `Ok(false)` — the comm check refused — the card says "could not stop
    /// the run".
    fn pair_stop(&mut self, cx: &mut Context<Self>) {
        if !self.pair_stop_ask {
            self.pair_stop_ask = true;
            cx.notify();
            return;
        }
        self.pair_stop_ask = false;
        self.pair_spawn_error = None;
        let home = pair_home();
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { pair_launch::stop(&home) })
                .await;
            let Some(view) = weak.upgrade() else {
                return;
            };
            view.update(cx, |view, cx| {
                view.pair_spawn_error = stop_message(result);
                cx.notify();
            });
        })
        .detach();
    }

    /// Two agents screen flow: the repo folder of the idle box, with the
    /// existing folders-only picker (PathPromptOptions, like pick_folder).
    fn pair_pick_folder(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the repo folder".into()),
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
                view.pair_folder = folder;
                cx.notify();
            });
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
        // Review task: the creation half is shared with `start_review`.
        self.create_session(id, folder, effort, String::new(), cx);
    }

    /// Review task: create a `Created` session with `folder`, `effort` and
    /// `draft`, put it on screen and refresh the list. `new_session` and
    /// `start_review` share it; the draft lands in the composer through
    /// `activate` (piece 10 step 4b).
    fn create_session(
        &mut self,
        id: String,
        folder: Option<String>,
        effort: String,
        draft: String,
        cx: &mut Context<Self>,
    ) {
        let mut chat = SessionChat::new(
            ChatState::new(self.cwd.clone()),
            SessionKind::Created,
            folder,
            effort,
        );
        chat.auto_approve = self.settings.auto_approve;
        chat.draft = draft;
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
    /// ends, so the sidebar and file panel widths are kept.
    fn settings_set_reading_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.reading_width_pref = Some(width);
        layout::save(&layout::Layout {
            reading_width: self.reading_width_pref,
            sidebar_width: self.sidebar_width_pref,
            file_panel_width: self.file_panel_width_pref,
        });
        cx.notify();
    }

    /// The wallpaper choice: how dark the image behind the window is.
    fn settings_set_wallpaper(&mut self, wallpaper: &str, cx: &mut Context<Self>) {
        self.settings.wallpaper = wallpaper.to_string();
        settings::save(&self.settings);
        cx.notify();
    }

    /// A flag row (Settings task part 2): one Agent or Notifications switch,
    /// saved at once.
    fn settings_set_flag(&mut self, flag: settings::Flag, value: bool, cx: &mut Context<Self>) {
        match flag {
            settings::Flag::Notebook => self.settings.notebook = value,
            settings::Flag::KeepThinking => self.settings.keep_thinking = value,
            settings::Flag::FoldEdits => self.settings.fold_edits = value,
            settings::Flag::AutoReview => self.settings.auto_review = value,
            settings::Flag::NotifyFinished => self.settings.notify_finished = value,
            settings::Flag::NotifyPermission => self.settings.notify_permission = value,
            settings::Flag::NotifyProblems => self.settings.notify_problems = value,
        }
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
                // File panel part 1: the session change closes the panel —
                // the file it showed belongs to the session left.
                self.file_panel = None;
                // Attachments task: the draft goes back in the stored form
                // — text and markers — so the attachments ride with it.
                let draft = self.composer_stored(cx);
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
        // Attachments task: the incoming draft splits here — the text goes
        // to the box, the attachments to the view — so another session
        // never carries them.
        let (text, attachments) = attachments::split(&draft);
        self.attachments = attachments;
        let textarea = self.textarea.clone();
        let window_handle = self.window_handle;
        // A click runs inside `update_window`, so the window is already being
        // updated and a second `update_window` on it fails; defer the composer
        // write to when the click has ended and the window is free.
        cx.defer(move |cx| {
            if let Err(error) = cx.update_window(window_handle, |_, window, cx| {
                textarea.update(cx, |s, cx| {
                    s.set_value(text, window, cx);
                    s.focus(window, cx);
                });
            }) {
                eprintln!("activate: the composer write failed: {error}");
            }
        });
        // The 2026-12-26 task: opening another session jumps the needle to
        // its value with `v = 0` — no spring across sessions, and the
        // incoming session's sweep never crosses over.
        self.needle_sweep = None;
        let now = Instant::now();
        let target = self.needle_target(now);
        self.needle.x = target;
        self.needle.v = 0.0;
        self.needle_last = now;
        self.needle_last_target = target;
        self.refresh_needle_number(now, true);
        self.refresh_needle(cx);
        // The 2026-12-26 task (repaired): the lamp restarts with the
        // session on screen — the cycle clears the answer of the session
        // left, and a session that runs asks at once again, so returning
        // to it never leaves no loop asking.
        self.restart_pulse(cx);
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

    /// Attachments task (Juan 2026-12-25), the view's first of the two
    /// helpers that join and split: the stored form of what the text box
    /// holds now — the box's text, then the attachments' markers after a
    /// blank line. Send, the queue and the drafts read it; the markers
    /// never show in the box.
    pub(crate) fn composer_stored(&self, cx: &App) -> String {
        attachments::join(&self.textarea.read(cx).value(), &self.attachments)
    }

    /// Attachments task: the stored form into the text box — the box's
    /// text and the view's attachments. A session change and every path
    /// that puts stored text in the box read it; what the text loses to
    /// the markers, the attachments carry.
    pub(crate) fn set_composer_stored(
        &mut self,
        stored: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (text, attachments) = attachments::split(stored);
        self.textarea
            .update(cx, |s, cx| s.set_value(&text, window, cx));
        self.attachments = attachments;
    }

    /// Attachments task part 2 (Juan 2026-12-25): the paths a drop or the
    /// "+" button brought become attachments — nothing is copied. An image
    /// (png, jpg, jpeg, webp, gif) goes through [`save_pasted_image`] like
    /// a pasted one; everything else, folders included, becomes an
    /// [`Attachment::File`] with its absolute path. The same path twice is
    /// added once, and an image whose bytes equal an attached image's is
    /// skipped — the same image dropped twice adds once (the attachments
    /// fix, Juan 2026-12-25). A path a marker cannot hold shows the usual
    /// notice. The attachments live on the view, so with no session open
    /// they still go to the start card's box.
    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for path in paths {
            // A relative path becomes absolute against the process cwd —
            // a marker holds absolute paths only.
            let path = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(&path))
                    .unwrap_or(path)
            };
            // The same path twice is added once.
            if self.attachments.iter().any(|held| held.path() == &path) {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.to_lowercase());
            let image = !path.is_dir()
                && ext
                    .as_deref()
                    .is_some_and(|ext| matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif"));
            if image {
                let ext = ext.as_deref().unwrap_or("png");
                let bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        self.attach_notice(&format!("Could not save the image: {error}"), cx);
                        continue;
                    }
                };
                // The same image dropped twice adds once: the second
                // drop's bytes equal the attached image's.
                if self.image_attached(&bytes) {
                    continue;
                }
                match composer::save_pasted_image(&bytes, ext) {
                    Ok(name) => match images::images_dir() {
                        Some(dir) => {
                            self.attachments.push(Attachment::Image(dir.join(name)));
                        }
                        None => {
                            self.attach_notice("Could not save the image", cx);
                        }
                    },
                    Err(error) => {
                        self.attach_notice(&format!("Could not save the image: {error}"), cx);
                    }
                }
            } else if attachments::file_marker_ok(&path.to_string_lossy()) {
                self.attachments.push(Attachment::File(path));
            } else {
                self.attach_notice(
                    &format!(
                        "Cannot attach {}: the path cannot go in a marker",
                        path.display()
                    ),
                    cx,
                );
            }
        }
        cx.notify();
    }

    /// Whether an image with these bytes is already attached — the same
    /// image dropped twice gives one card (the attachments fix, Juan
    /// 2026-12-25). An unreadable card never counts as a duplicate.
    fn image_attached(&self, bytes: &[u8]) -> bool {
        self.attachments.iter().any(|held| match held {
            Attachment::Image(path) => {
                std::fs::read(path).is_ok_and(|held_bytes| held_bytes == bytes)
            }
            Attachment::File(_) => false,
        })
    }

    /// Attachments task part 2: the "+" button — the file picker, files
    /// only, several allowed. The chosen paths become attachments like a
    /// drop's; cancel does nothing; an error or no picker shows the usual
    /// notice.
    pub(crate) fn attach_files_prompt(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn(async move |weak: WeakEntity<ChatView>, cx: &mut AsyncApp| {
            let result = answer.await;
            let Some(view) = weak.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(Some(paths))) => view.update(cx, |view, cx| view.add_paths(paths, cx)),
                // Cancel does nothing.
                Ok(Ok(None)) => {}
                _ => view.update(cx, |view, cx| {
                    view.attach_notice("Could not open the file picker", cx)
                }),
            }
        })
        .detach();
    }

    /// The usual notice — the muted line above the composer, as the paste
    /// flow's errors show it.
    fn attach_notice(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.notice = Some(text.to_string());
        }
        cx.notify();
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_count += 1;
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

        let title_bar =
            self.title_bar_block(window, cx, weak.clone(), probe.clone(), sidebar_width);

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
        // New dock step 1/3: the dock's width — the chat column's width,
        // the window minus the sidebar and an open file panel. Under
        // 700 px the dock keeps today's arrangement of the two parts; at
        // 700 px or more the SPEED cell stands at the right, full height.
        let dock_room = f32::from(window.bounds().size.width)
            - if self.sidebar {
                sidebar_width
            } else {
                0.
            };
        let dock_panel = if self.file_panel.is_some() && !self.settings_open {
            file_panel::panel_width(dock_room, self.file_panel_width_pref)
        } else {
            0.
        };
        let dock_narrow = dock_room - dock_panel < 700.;
        // The 2026-12-26 task: the needle loop reads the dock's width —
        // the narrow dock keeps `x = target`, no motion.
        self.dock_narrow = dock_narrow;
        // The 2026-12-26 task: the needle's own view — this frame's mode,
        // and the values the sibling draws when it is on top. This render
        // runs in the prepaint phase; the sibling's canvas prepaint
        // callback runs after it, in the same frame, and reads both — so
        // a mode flip and the gauge's bounds land on one frame, never on
        // two, and no frame carries two needles or none.
        let needle_on_top = self.needle_on_top();
        self.needle_on_top_now = needle_on_top;
        if let Some(needle) = self.needle_view.clone() {
            let (x, number) = (self.needle.x, self.needle_number);
            let live = self
                .active_chat()
                .and_then(|chat| chat.state.live_rate(Instant::now()));
            let tremble_amp = if cx.reduce_motion() {
                0.0
            } else {
                gauge::tremble_amplitude(live)
            };
            let tremble_t = self.needle_epoch.elapsed().as_secs_f32();
            // The yin-yang task (Juan 2026-12-28): the symbol's state the
            // sibling draws over the title-bar cell — the angle every
            // render writes here and every tick pushes, the apart flag,
            // and the two cards (the eyes' colours) or `None` with any
            // other number, when the cell does not draw.
            let yinyang_angle = self.yinyang_angle;
            let yinyang_apart = self
                .title_status
                .as_ref()
                .is_some_and(|status| status.separate);
            let yinyang_cards = self.title_status.as_ref().and_then(|status| {
                match status.gpus.as_slice() {
                    [c1, c2] => Some((c1.clone(), c2.clone())),
                    _ => None,
                }
            });
            needle.update(cx, move |n, _| {
                n.on_top = needle_on_top;
                n.x = x;
                n.number = number;
                n.tremble_amp = tremble_amp;
                n.tremble_t = tremble_t;
                n.yinyang_angle = yinyang_angle;
                n.yinyang_apart = yinyang_apart;
                n.yinyang_cards = yinyang_cards;
            });
        }
        // Status strip task STEP 3: the empty session carries its status
        // text under the centred block, as the footer did; the session
        // with messages carries the cells in the bottom dock (below).
        let mut strip = self.status_strip(
            window,
            empty_session,
            &tokens,
            probe.clone(),
            self.text_probe.clone(),
            weak.clone(),
            dock_narrow,
            !cx.reduce_motion(),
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
            // Attachments task part 2 (Juan 2026-12-25): dropping files on
            // the chat area attaches them; a light border shows while they
            // are over it.
            .on_drop::<ExternalPaths>({
                let weak = weak.clone();
                move |paths: &ExternalPaths, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            view.add_paths(paths.paths().to_vec(), cx);
                        });
                    }
                }
            })
            .drag_over::<ExternalPaths>(|style, _, _, _| {
                style
                    .border_1()
                    .border_color(theme::nn_cyan().alpha(0.35))
            })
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
                // New dock step 1/3: an empty session only draws the one-line
                // status — the cells belong to the dock, which an empty
                // session does not have.
                let strip_el = match strip {
                    crate::strip::StripParts::Line(line) => line,
                    crate::strip::StripParts::Cells { .. } => div().into_any_element(),
                };
                chat_column = chat_column.child(
                    div()
                        .w_full()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(reading_width))
                                .child(strip_el),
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
            let (task_line, text_row, controls_row) =
                self.composer_rows(window, cx, weak.clone(), probe.clone(), &tokens, true);
            // New dock step 1/3: the card around the text box is gone — its
            // background, side borders, radius and shadow. The focus is a
            // 1 px line under the text row, in the colours the card's border
            // already picked: `#22E4F2` at alpha `0xB3` while the box has
            // the focus, `#124752` at rest.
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
            // The composer rows — the task line when there is one, the text
            // row, the 1 px focus line, the controls row — probed as
            // `composer`, as today.
            let composer_rows_el = div()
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
                .child(text_row)
                .child(div().w_full().h(px(1.)).bg(card_border))
                .child(controls_row);
            // New dock step 1/3: the two parts of the strip, apart — the
            // dock places each one. The dock only exists in a session with
            // messages, so the line variant never reaches the dock; it is
            // placed like the old one-line footer all the same.
            let (context_el, speed_el, line_el) = match strip.take() {
                Some(crate::strip::StripParts::Cells { context, speed }) => {
                    (Some(context), Some(speed), None)
                }
                Some(crate::strip::StripParts::Line(line)) => (None, None, Some(line)),
                None => (None, None, None),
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
                // New dock step 1/3: under the 2 px top edge, one row. At
                // 700 px of dock or more: the left column (flex_1, min_w_0)
                // — the composer rows and, at its bottom, the CONTEXT part —
                // then the 1 px separator and the SPEED cell, 400 px wide,
                // as tall as the whole row. Under 700 px the dock keeps
                // today's arrangement: the composer rows, then the two
                // parts side by side at the bottom, edge to edge.
                .child(if dock_narrow {
                    let mut body = div()
                        .w_full()
                        .flex()
                        .flex_col()
                        // Dock-polish task STEP 1: the 6 px above the first
                        // row; the composer rows keep the dock's 18 px side
                        // padding in their own wrapper — the two parts at
                        // the bottom stay edge to edge, as today.
                        .pt(px(6.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .px(px(18.))
                                .child(composer_rows_el),
                        );
                    match (line_el, context_el, speed_el) {
                        (_, Some(context), Some(speed)) => {
                            body = body.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .child(context)
                                    .child(crate::strip::strip_separator())
                                    .child(speed),
                            );
                        }
                        (Some(line), _, _) => body = body.child(line),
                        _ => {}
                    }
                    body.into_any_element()
                } else {
                    // New dock step 2/3: the CONTEXT cell's background
                    // reaches the dock's left edge and the separator again —
                    // only the composer rows (the text row and the controls)
                    // keep the dock's 18 px of side padding, in their own
                    // wrapper, as the narrow dock does.
                    let mut column = div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .pt(px(6.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .px(px(18.))
                                .child(composer_rows_el),
                        );
                    match (line_el, context_el) {
                        (Some(line), _) => column = column.child(line),
                        (None, Some(context)) => column = column.child(context),
                        (None, None) => {}
                    }
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .child(column)
                        .child(crate::strip::strip_separator())
                        .child(
                            speed_el
                                .unwrap_or_else(|| div().flex_shrink_0().into_any_element()),
                        )
                        .into_any_element()
                })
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
            // Settings task part 3: the panel just opened — read the
            // folder sizes and the engine file's time on the background
            // executor, not here. The layout tests never start an engine,
            // so they keep the "…".
            if !self.settings_panel_open {
                self.settings_panel_open = true;
                self.settings_storage = None;
                self.settings_engine_built = None;
                if self.client.is_some() {
                    self.start_settings_read(cx);
                }
            }
            chat_column = chat_column.child(settings::panel(self, &weak, &probe));
        } else if self.settings_panel_open {
            self.settings_panel_open = false;
        }

        // Two agents screen (Juan 2026-12-29): the read-only screen over a
        // dsh-pair run, in the place of the settings panel. The panel just
        // opened — read ~/dsh-pair-home on the background executor, not
        // here; until the first read answers the card shows "…", as the
        // settings do.
        if self.pair_open {
            if !self.pair_panel_open {
                self.pair_panel_open = true;
                self.pair_data = None;
                self.pair_token += 1;
                // A fresh opening starts without a Stop ask, without an
                // old spawn error, without the goal box over a run,
                // without an ended-child line and without a pending Plan
                // or Start click.
                self.pair_stop_ask = false;
                self.pair_spawn_error = None;
                self.pair_goal_box_open = false;
                self.pair_action_pending = false;
                self.pair_run_log_tail = None;
                self.pair_planner_ended = false;
                if self.client.is_some() {
                    self.start_pair_read(cx);
                }
            }
            let window_width = f32::from(window.bounds().size.width);
            chat_column =
                chat_column.child(pair_view::panel(self, &weak, &probe, window_width));
        } else if self.pair_panel_open {
            self.pair_panel_open = false;
            // Closing the panel cancels the Stop ask and goes back to the
            // run: the goal box closes with it, and so do the ended-child
            // lines.
            self.pair_stop_ask = false;
            self.pair_goal_box_open = false;
            self.pair_action_pending = false;
            self.pair_run_log_tail = None;
            self.pair_planner_ended = false;
        }

        // File panel part 1: the panel's place — a child of `body` after
        // the chat column. Its room is the window width minus the sidebar
        // (0 when the sidebar is hidden); the width is the smaller of 45%
        // of the room and the room minus the chat's floor, and under 360 px
        // the panel takes the whole room and the chat column is not drawn.
        // While the settings panel is open the file panel is not drawn.
        let window_width = f32::from(window.bounds().size.width);
        let room = window_width - if self.sidebar { sidebar_width } else { 0. };
        let panel_width = file_panel::panel_width(room, self.file_panel_width_pref);
        let panel_takes_all = panel_width >= room;
        let panel = if self.settings_open {
            None
        } else {
            self.file_panel_element(&weak, panel_width, panel_takes_all)
        };

        let mut body = div().flex().flex_row().flex_1().min_h_0();
        if let Some(sidebar) = sidebar {
            body = body.child(sidebar);
        }
        match panel {
            // The panel takes the place of the chat: the chat column is not
            // drawn. Focus the root once, on the first frame after the panel
            // opens, so Escape still arrives; after that another field may
            // keep the focus.
            Some(panel) if panel_takes_all => {
                if let Some(file_panel) = self.file_panel.as_mut() {
                    if file_panel.needs_focus {
                        file_panel.needs_focus = false;
                        self.root_focus.focus(window, cx);
                    }
                }
                body = body.child(panel);
            }
            Some(panel) => {
                body = body.child(chat_column).child(panel);
            }
            None => {
                body = body.child(chat_column);
            }
        }

        // Piece 10 step 5: the wallpaper layer behind everything — the skin
        // paints the photo cover-fit under a rgba(3,9,13,.40) veil. GPUI has
        // no object-position, so the crop is centred instead of the skin's
        // `center 55%` (RESULTS.md). A missing or failing file leaves the
        // base colour and the veil; the layout test covers that.
        // Wallpaper centred on the chat (Juan 2026-12-24): with the sidebar
        // open the layer starts at the sidebar's right edge and takes the
        // rest of the window, so the cover-fit picture is centred on the
        // chat column instead of the whole window. The sidebar keeps its
        // own blurred photo (sidebar.rs) — the two pictures no longer line
        // up — and the veil below stays over the whole window.
        let wallpaper = self.theme_dir.join("wallpaper.jpg");
        let sidebar_shown = self.sidebar;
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
            // Two agents screen (Juan 2026-12-29): the menu opens it; no
            // keyboard shortcut.
            .on_action(cx.listener(Self::on_open_pair))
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
            .child({
                // Wallpaper centred on the chat (Juan 2026-12-24): with the
                // sidebar open the layer starts at the sidebar's right edge
                // (`sidebar_width`) and reaches the window's right edge, at
                // the window's full height; the cover-fit picture then sits
                // centred on the chat column by itself. Hidden sidebar: the
                // whole window, as before. The layer clips its own overflow.
                let mut layer = div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .overflow_hidden()
                    // Layout test: the wallpaper is centred on the chat, so
                    // its bounds are captured and compared with the sidebar's
                    // right edge and the chat column's middle.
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
                    );
                if sidebar_shown {
                    layer = layer.left(px(sidebar_width)).right_0();
                } else {
                    layer = layer.left_0().right_0();
                }
                layer
            })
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

/// Two agents screen flow: the pair home — `~/dsh-pair-home` in production.
/// The read and spawn functions take it as a parameter, so tests pass a temp
/// folder and never touch `~/dsh-pair-home`.
fn pair_home() -> std::path::PathBuf {
    std::env::var_os("HOME")
        .map(|home| std::path::Path::new(&home).join("dsh-pair-home"))
        .unwrap_or_else(|| std::path::PathBuf::from("dsh-pair-home"))
}

/// Two agents second run: what the card says after a Stop — `None` when the
/// group kill was sent (`Ok(true)`), "could not stop the run" when the
/// comm check refused (`Ok(false)`), the spawn's error on `Err`.
fn stop_message(result: Result<bool, String>) -> Option<String> {
    match result {
        Ok(true) => None,
        Ok(false) => Some("could not stop the run".to_string()),
        Err(e) => Some(e),
    }
}

/// Two agents second run: the receipt decision of the Plan and Start flows —
/// what the two view flags become after the child's receipt. Any receipt,
/// `Some(true)` or `Some(false)`, turns the button back on: the first
/// element says `pair_action_pending` becomes false. The second element says
/// whether the ended line shows, and only `Some(true)` — the child ended
/// without writing its file — shows it: the amber "the planner ended" for the
/// plan (`pair_planner_ended`) and the last 10 lines of run.log for the run
/// (`pair_run_log_tail`). No receipt — the receiver dropped — changes
/// nothing. Pure, so the behaviour is testable without spawning.
fn pair_receipt_flags(receipt: Option<bool>) -> (bool, bool) {
    match receipt {
        Some(true) => (true, true),
        Some(false) => (true, false),
        None => (false, false),
    }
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
        // New dock step 2/3: the SPEED gauge's dial face and hub, embedded
        // like the brand sign. The face carries the ticks, the "tok/s" label
        // and the six odometer boxes; the cap is the 28 px hub over the
        // needle's pivot. Both have transparent corners.
        if path == "gauge_face.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/gauge_face.png"
            ))));
        }
        if path == "gauge_cap.png" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/gauge_cap.png"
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
    // The 2026-12-26 task (STEP 1): the window opens where Juan left
    // it, and only X11 (XWayland) can ask for a place. When the
    // session is a Wayland one with an X server beside it (XWayland)
    // and the app was not asked to stay on Wayland (RUSTIA_WAYLAND=1),
    // the window runs under X11: WAYLAND_DISPLAY leaves the
    // environment for the whole app — gpui then builds an X11 window —
    // and the engine process gets it back at its spawn, so the agent's
    // commands see the same desktop as before. This runs before any
    // thread: the value is kept here and restored around the spawn.
    let wayland_display = std::env::var_os("WAYLAND_DISPLAY")
        .filter(|_| std::env::var_os("DISPLAY").is_some())
        .filter(|_| std::env::var("RUSTIA_WAYLAND").ok().as_deref() != Some("1"));
    if wayland_display.is_some() {
        std::env::remove_var("WAYLAND_DISPLAY");
    }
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
    // Settings task part 2: the engine flags come from the settings — the
    // working memory off and the thoughts kept change the arguments.
    let engine_args = settings::engine_args(&settings);
    // The engine process the app starts gets WAYLAND_DISPLAY back, so
    // the agent's commands see the same desktop as before: the value
    // the start kept leaves the environment again right after the
    // spawn — before the window opens, gpui must not see it.
    if let Some(display) = &wayland_display {
        std::env::set_var("WAYLAND_DISPLAY", display);
    }
    let client = match Client::spawn(&server_path, &engine_args, &opts) {
        Ok(client) => client,
        Err(e) => {
            eprintln!("dsh-app: cannot start {server_path}: {e}");
            std::process::exit(1);
        }
    };
    if wayland_display.is_some() {
        std::env::remove_var("WAYLAND_DISPLAY");
    }
    // Settings task part 3: when the engine started and from which file —
    // the Engine section shows both and flags a newer engine file.
    let engine_started = SystemTime::now();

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
            // The 2026-12-26 task: the window opens where Juan left it —
            // the saved bounds and state. A missing, broken or unusable
            // file opens with today's default: the size under 600 x 400,
            // or less than 100 x 100 px of the window on one of the
            // monitors connected now.
            let monitors: Vec<(f32, f32, f32, f32)> = cx
                .displays()
                .iter()
                .map(|display| {
                    let bounds = display.bounds();
                    (
                        f32::from(bounds.origin.x),
                        f32::from(bounds.origin.y),
                        f32::from(bounds.size.width),
                        f32::from(bounds.size.height),
                    )
                })
                .collect();
            // The 2026-12-26 task (STEP 3): the saved record is loaded
            // once — it sets the bounds the window opens with, and the
            // placing at startup reads it again below.
            let saved = window_state::load();
            options.window_bounds = Some(window_state::startup_bounds(
                saved,
                &monitors,
                WindowBounds::centered(None, size(px(960.), px(700.)), cx),
            ));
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
                    // The 2026-12-26 task: the window's root is
                    // `WindowShell` — the chat cached behind, the needle
                    // over it. One probe map serves both: ChatView's gauge
                    // writes the `"speed-gauge"` bounds into it, the
                    // needle's view reads them to take its position.
                    let probe: Rc<RefCell<HashMap<String, Bounds<Pixels>>>> =
                        Rc::new(RefCell::new(HashMap::new()));
                    let needle = cx.new(|_| needle_view::NeedleView::new(probe.clone()));
                    let chat: Entity<ChatView> = cx.new(|cx| {
                        let mut view = ChatView::new(
                            window,
                            cx,
                            Some(client),
                            cwd.clone(),
                            probe,
                        );
                        // Settings task part 3: the engine file and the
                        // moment it started — the Engine section reads the
                        // file's time against the start.
                        view.engine_path = Some(server_path.into());
                        view.engine_started = Some(engine_started);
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
                        // The 2026-12-26 task: the needle's own view — a
                        // tick notifies it, not this view, while the
                        // needle is on top.
                        view.needle_view = Some(needle.clone());
                        // Title status task: the git and GPU reads start
                        // here — never in `ChatView::new`, so the layout
                        // tests do not spawn them.
                        view.start_title_status(cx);
                        view
                    });
                    // The 2026-12-26 task: the window's root — the chat
                    // behind it, cached; the needle over it, painted
                    // after. A tick notifies the needle; the window
                    // behind it is reused.
                    let shell = cx.new(|_| needle_view::WindowShell { chat, needle });
                    // The 2026-12-26 task: the window is remembered where
                    // it was left — every bounds change arms a save 300 ms
                    // out; a newer change supersedes the pending one, so
                    // one save follows the last change. The saved bounds
                    // are the window's INNER bounds: the window draws its
                    // own shadow, and saving the outer size would make it
                    // grow at every start. While maximized or fullscreen,
                    // the restore size is the last windowed bounds seen.
                    let save_generation = Rc::new(RefCell::new(0u64));
                    let last_windowed = Rc::new(RefCell::new(None::<Bounds<Pixels>>));
                    // The 2026-12-26 task (STEP 3): nothing is saved
                    // until the placing has ended, so GNOME's centre
                    // never overwrites the file. The placing starts
                    // below, once the observer is in place.
                    let placing = Rc::new(RefCell::new(false));
                    let observer = shell.update(cx, |_, cx| {
                        cx.observe_window_bounds(window, {
                            let save_generation = save_generation.clone();
                            let last_windowed = last_windowed.clone();
                            let placing = placing.clone();
                            move |_, window, cx| {
                                if *placing.borrow() {
                                    return;
                                }
                                let bounds = window.inner_window_bounds();
                                // The 2026-12-26 task (STEP 3): the
                                // place and the size come from the real
                                // rectangle when there is an Xcb handle;
                                // a window held in half a screen is
                                // "windowed" with that rectangle.
                                let record =
                                    window_state::record(window, bounds, *last_windowed.borrow());
                                if record.state == window_state::WindowState::Windowed {
                                    *last_windowed.borrow_mut() = Some(Bounds::new(
                                        point(px(record.x), px(record.y)),
                                        size(px(record.width), px(record.height)),
                                    ));
                                }
                                let generation = {
                                    let mut generation = save_generation.borrow_mut();
                                    *generation += 1;
                                    *generation
                                };
                                // The async task borrows its own clone of
                                // the counter: the observer closure is
                                // `FnMut`, so it cannot move the capture.
                                let save_generation = save_generation.clone();
                                cx.spawn(async move |_, cx: &mut AsyncApp| {
                                    cx.background_executor()
                                        .timer(Duration::from_millis(300))
                                        .await;
                                    // A newer change supersedes this save:
                                    // only the newest generation writes.
                                    if *save_generation.borrow() == generation {
                                        window_state::save(&record);
                                    }
                                })
                                .detach();
                            }
                        })
                    });
                    // The 2026-12-26 task (STEP 3): after the window is
                    // shown, place it where it was left — once — when
                    // the size is at least 600 x 400 and the rectangle
                    // is on one of the monitors RandR gives now. Under
                    // Wayland (no Xcb handle) the placing does nothing
                    // and the window opens where the desktop puts it.
                    // (edition 2021 has no let chains: the checks nest)
                    if x11_place::xcb_window_id(window).is_some() {
                        if let Some(record) = saved {
                            if record.width >= 600.0 && record.height >= 400.0 {
                                let scale = window.scale_factor();
                                let rect = x11_place::Rect {
                                    x: x11_place::to_physical(record.x, scale),
                                    y: x11_place::to_physical(record.y, scale),
                                    w: x11_place::to_physical(record.width, scale),
                                    h: x11_place::to_physical(record.height, scale),
                                };
                                if x11_place::on_a_monitor(rect, &x11_place::monitors()) {
                                    *placing.borrow_mut() = true;
                                    if !x11_place::place(
                                        window,
                                        rect,
                                        record.state,
                                        cx,
                                        placing.clone(),
                                    ) {
                                        // The placing never starts: saving
                                        // goes on as today.
                                        *placing.borrow_mut() = false;
                                    }
                                }
                            }
                        }
                    }
                    // The observer lives with the window: dropping the
                    // subscription would unregister it at once.
                    observer.detach();
                    shell
                },
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
