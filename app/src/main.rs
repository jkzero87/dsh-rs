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
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::base::ElementExt as _;
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::assets::Assets;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::{Escape as InputEscape, InputEvent, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, TitleBar, TITLE_BAR_HEIGHT};
use serde_json::{json, Value};
use uuid::Uuid;

mod client;
mod last_folder;
mod layout;
mod notify;
mod state;
mod theme;
#[cfg(test)]
mod layout_test;

use client::{next_batch, Client, ClientOpts, ServerMsg};
use notify::NotifyEvent;
use state::{
    defer_sentence, parse_turn_changes, todo_shown_status,
    AppMsg, ApprovalStatus, ChatState, Changes, DeltaEffect, Item, ItemKind, Status, TodoStatus,
};

actions!(chat, [Stop]);

/// Context for app-level key bindings (Escape -> Stop when the input is not
/// focused; the input's own "Input" context handles Escape while focused and
/// propagates it here when there is nothing to dismiss).
const CHAT_CONTEXT: &str = "Chat";

const TICK_INTERVAL: Duration = Duration::from_secs(1);

const PROVIDER: &str = "basalt-local";
const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const MAX_TOKENS: u64 = 16384;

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

/// The 2026-12-21 audit's expansion, as the file tools do it: a path that is
/// exactly "~" or starts with "~/" means the home folder; "~user" and a "~"
/// in the middle stay as they are.
fn expand_home_tilde(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if path == "~" {
        return home;
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{}/{rest}", home.trim_end_matches('/'));
    }
    path.to_string()
}

/// The 2026-12-21 audit, fixed in the 2026-12-22 audit: when the text to
/// send contains "Repo: <path>", the path ends at the first comma,
/// whitespace or line end — a path in quotes or backticks may hold spaces
/// and ends at its closing character — and a trailing period is not part of
/// it. When that path (with ~ expanded) is neither the session folder nor
/// contains it, the first Send does not send: this returns the muted line
/// shown above the composer, which names only the two paths. A second Send
/// with the same text goes through (the caller compares with the line it
/// stored), and editing the text clears it.
fn repo_warning(text: &str, folder: &str) -> Option<String> {
    const MARKER: &str = "Repo: ";
    let start = text.find(MARKER)? + MARKER.len();
    let named = named_repo_path(&text[start..])?;
    if named.is_empty() {
        return None;
    }
    let expanded = expand_home_tilde(named);
    let folder = expand_home_tilde(folder);
    let named_path = std::path::Path::new(&expanded);
    let folder_path = std::path::Path::new(&folder);
    // Silent only when the session folder is the named folder or inside it:
    // a session in $HOME naming ~/dsh-rs is a warning, not the session's own
    // ground (the 2026-12-22 audit — the old check also went silent when the
    // named folder was inside the session folder).
    if named_path == folder_path || folder_path.starts_with(named_path) {
        return None;
    }
    Some(format!(
        "This task names {named} but this session's folder is {folder}. Press Send again to send it anyway."
    ))
}

/// The repo path that follows the "Repo: " marker. It ends at the first
/// comma, whitespace or line end; a path opened with a quote or backtick
/// (`"`, `'`, `` ` ``) may hold spaces and ends at its matching closing
/// character. An unquoted path drops a trailing period — the end of a
/// sentence, not part of the path. `None` means nothing usable follows the
/// marker (an unclosed quote names no path).
fn named_repo_path(rest: &str) -> Option<&str> {
    let rest = rest.trim_start();
    match rest.chars().next() {
        Some(q @ ('"' | '\'' | '`')) => {
            // The path runs to the next occurrence of the same quote.
            let after = &rest[1..];
            let end = after.find(q)?;
            Some(&rest[1..1 + end])
        }
        _ => {
            let end = rest
                .find(|c: char| c == ',' || c.is_whitespace())
                .unwrap_or(rest.len());
            Some(rest[..end].trim_end_matches('.'))
        }
    }
}

/// What a Send resolves to: an on-demand compaction, an unknown slash
/// command (rejected with a muted line, the text kept), or an ordinary
/// message.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SendKind {
    /// An ordinary message.
    Message,
    /// `/compact`, optionally with the text to preserve.
    Compact(Option<String>),
    /// A one-word `/…` that is not a known command and not a path.
    UnknownCommand,
}

/// Classify a trimmed Send. `/compact` and `/compact <text>` (also across a
/// line break) compact on demand; a single word starting with `/` that is
/// neither a known command nor a path is an unknown command; everything else
/// is a message. `/compactar` and a `/compact` inside a sentence stay
/// ordinary messages.
fn classify_send(text: &str) -> SendKind {
    if text == "/compact" {
        return SendKind::Compact(None);
    }
    if let Some(rest) = text.strip_prefix("/compact ") {
        return SendKind::Compact(Some(rest.trim().to_string()));
    }
    if let Some(rest) = text.strip_prefix("/compact\n") {
        return SendKind::Compact(Some(rest.trim().to_string()));
    }
    if is_unknown_command(text) {
        return SendKind::UnknownCommand;
    }
    SendKind::Message
}

/// True for a single word that starts with `/`, is not a known command (it
/// does not begin with `/compact`) and is not a path (no `/` after the first
/// character, as in `/home/x`).
fn is_unknown_command(text: &str) -> bool {
    if !text.starts_with('/') || text.chars().any(char::is_whitespace) {
        return false;
    }
    if text.starts_with("/compact") {
        return false;
    }
    !text[1..].contains('/')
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
            repo_warning: None,
            queue: Vec::new(),
            // Design task step 5: the task list starts collapsed; a click in
            // the composer card's first line expands it for this session.
            todo_folded: true,
        }
    }
}

/// Which width a drag is moving (sidebar task step 3). The reading column is
/// centred, so its two handles move the width twice the pointer travel; the
/// sidebar's right-edge handle moves it one to one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WidthHandle {
    ReadingLeft,
    ReadingRight,
    Sidebar,
}

impl WidthHandle {
    /// The smallest width this handle may reach, in px.
    fn min_width(self) -> f32 {
        match self {
            WidthHandle::Sidebar => theme::SIDEBAR_WIDTH_MIN,
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => theme::READING_WIDTH_MIN,
        }
    }

    /// The default width a double click restores, in px.
    fn default_width(self) -> f32 {
        match self {
            WidthHandle::Sidebar => theme::SIDEBAR_WIDTH_DEFAULT,
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                theme::READING_WIDTH_DEFAULT
            }
        }
    }

    /// Whether this handle moves the width by twice the pointer travel: the
    /// reading column is centred, so both edges move outward together.
    fn doubled_travel(self) -> bool {
        !matches!(self, WidthHandle::Sidebar)
    }
}

/// The state of an in-flight width drag (sidebar task step 3). The limits are
/// computed when the drag starts, so a window resize mid-drag cannot break
/// the clamp; the saved preference is written when the drag ends.
#[derive(Debug, Clone, Copy)]
struct WidthDrag {
    handle: WidthHandle,
    /// The width the drag started from, in px (already clamped for display).
    start_width: f32,
    /// The pointer x of the press that started the drag.
    origin_x: f32,
    /// The pointer x the width was last advanced to.
    applied_x: f32,
    /// The largest width the drag may reach, in px.
    max_width: f32,
    /// True once the pointer moved; a press without movement saves nothing.
    moved: bool,
}

/// The reading column's text width to draw (sidebar task step 3): the saved
/// preference clamped between the 640 px floor and `chat_width - 176` — dsh's
/// `resolveContentWidth`. Without a preference the default 760 shows. A chat
/// area too narrow for the floor shows the floor: the saved preference is
/// never overwritten by the clamp, only by a drag.
fn resolve_reading_width(chat_width: f32, preference: Option<f32>) -> f32 {
    let preference = preference.unwrap_or(theme::READING_WIDTH_DEFAULT);
    let max = theme::READING_WIDTH_MIN.max(chat_width - theme::READING_EDGE_BUDGET);
    preference.clamp(theme::READING_WIDTH_MIN, max)
}

/// The sidebar width to draw (sidebar task step 3): the saved preference
/// clamped to 240..=480 and to what the window allows — the chat area keeps
/// at least [`theme::CHAT_MIN_WIDTH`] (640 px of text plus the 48 px panel
/// gutter) when the window can afford it. A window too narrow for the
/// sidebar floor at any width shows the floor.
fn resolve_sidebar_width(window_width: f32, preference: Option<f32>) -> f32 {
    let preference = preference
        .unwrap_or(theme::SIDEBAR_WIDTH_DEFAULT)
        .clamp(theme::SIDEBAR_WIDTH_MIN, theme::SIDEBAR_WIDTH_MAX);
    let room = window_width - theme::CHAT_MIN_WIDTH;
    if room < theme::SIDEBAR_WIDTH_MIN {
        theme::SIDEBAR_WIDTH_MIN
    } else {
        preference.min(room).max(theme::SIDEBAR_WIDTH_MIN)
    }
}

/// Advance a width drag to pointer x `x` (sidebar task step 3): the pure
/// heart of the drag. Returns the new width and the pointer x the width was
/// advanced to. The centred reading column changes by twice the pointer
/// travel from the press, the sidebar one to one; the result stays inside
/// `[min_width, drag.max_width]`.
fn apply_width_drag(drag: &WidthDrag, x: f32, min_width: f32) -> (f32, f32) {
    let outward = match drag.handle {
        // The left handle grows the centred column by moving left.
        WidthHandle::ReadingLeft => drag.origin_x - x,
        WidthHandle::ReadingRight | WidthHandle::Sidebar => x - drag.origin_x,
    };
    let factor = if drag.handle.doubled_travel() {
        2.0
    } else {
        1.0
    };
    let width = (drag.start_width + factor * outward).clamp(min_width, drag.max_width);
    (width, x)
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
    List,
    /// A `session/compact` (the `/compact` command): the response is one
    /// muted line in the transcript and updates the context figure.
    Compact { session: String },
}

struct ChatView {
    /// Every session the view knows about, keyed by session id. The first
    /// session is created at startup; sidebar rows open more (piece 10 step
    /// 4b).
    sessions: HashMap<String, SessionChat>,
    /// The session on screen. Always `Some` after `new`.
    active: Option<String>,
    /// The sidebar rows from the last `session/list` response, plus the live
    /// dots (piece 10 step 4b).
    rows: Vec<SessionRow>,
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
    /// Piece 10 step 6: the effort new sessions inherit unless the session
    /// on screen carries one. `main` sets it from `--effort`; the default
    /// is [`DEFAULT_NEW_SESSION_EFFORT`].
    default_effort: String,
    scroller: Entity<MessageScrollerState>,
    textarea: Entity<TextareaState>,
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
        // Sidebar task step 3: the saved layout (reading column and sidebar
        // widths) loads here; a missing or corrupt file leaves the defaults.
        let layout = layout::load();
        let scroller =
            cx.new(|cx| MessageScrollerState::new(0, cx).with_alignment(ListAlignment::Bottom));
        let textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Ask something…  (Enter sends, Shift+Enter newline)")
                .submit_on_enter(true)
                // Design task step 5: the composer is one line high and grows
                // with the text up to 8, then scrolls inside.
                .auto_grow(1, 8)
        });

        // The first session: created here, empty, no resume (piece 10 step
        // 4b). Its id has the UUID form the server adopts as the log id.
        let first_id = new_session_id();
        let mut sessions = HashMap::new();
        sessions.insert(
            first_id.clone(),
            SessionChat::new(
                ChatState::new(cwd.clone()),
                SessionKind::Created,
                None,
                DEFAULT_NEW_SESSION_EFFORT.to_string(),
            ),
        );

        let mut view = Self {
            sessions,
            active: Some(first_id),
            rows: Vec::new(),
            sidebar: true,
            pending_requests: HashMap::new(),
            client,
            cwd,
            default_effort: DEFAULT_NEW_SESSION_EFFORT.to_string(),
            scroller,
            textarea: textarea.clone(),
            initialized: false,
            init_id,
            window_handle: window.window_handle(),
            tick_generation: 0,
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
                    let text = textarea.read(cx).value().to_string();
                    this.send(&text, window, cx);
                }
                InputEvent::Change => {
                    // The 2026-12-21 audit: editing the text clears the
                    // wrong-folder warning.
                    if let Some(chat) = this.active_chat_mut() {
                        chat.repo_warning = None;
                    }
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
        view.request_list();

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

    fn send(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() || !self.initialized {
            return;
        }
        let Some(session_id) = self.active.clone() else {
            return;
        };
        // The `/compact` command and the unknown-command guard run before the
        // repo warning: a compaction is not a task, and an unknown command is
        // never sent.
        match classify_send(&text) {
            SendKind::UnknownCommand => {
                self.reject_unknown_command(&session_id, &text, cx);
                return;
            }
            SendKind::Compact(instructions) => {
                self.send_compact(&session_id, instructions, window, cx);
                return;
            }
            SendKind::Message => {}
        }
        // The 2026-12-21 audit: a task naming another repo folder is not
        // sent by the first Send. The warning waits for the same text again;
        // editing the text clears it (the textarea's Change listener).
        if let Some(chat) = self.sessions.get_mut(&session_id) {
            let warning = chat
                .folder
                .as_deref()
                .and_then(|folder| repo_warning(&text, folder));
            match warning {
                Some(warning) if chat.repo_warning.as_deref() == Some(warning.as_str()) => {
                    // The second Send with the same text: it goes through.
                    chat.repo_warning = None;
                }
                Some(warning) => {
                    chat.repo_warning = Some(warning);
                    cx.notify();
                    return;
                }
                None => chat.repo_warning = None,
            }
        }
        // Piece 10 step 7 rule 1: typing while the session runs queues the
        // text — it waits in the queue card until an idle sends it. The
        // exception: while a resume of this session is in flight the text is
        // still in the textarea (the resume carries it), so Enter does
        // nothing.
        if self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.running)
        {
            let resume_in_flight = self.pending_requests.values().any(|pending| {
                matches!(pending, PendingRequest::Resume { session, .. } if session == &session_id)
            });
            if !resume_in_flight {
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.queue.push(text.clone());
                }
                // The input cleans with the queue: the text now waits above
                // the composer, not in it.
                self.textarea.update(cx, |s, cx| {
                    s.clean(window, cx);
                    s.focus(window, cx);
                });
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.draft = String::new();
                }
                cx.notify();
            }
            return;
        }
        let needs_resume = self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.kind == SessionKind::Loaded && !chat.resumed);
        if needs_resume {
            // A session opened from the sidebar resumes before its first
            // prompt (piece 10 step 4b). The draft stays in the textarea
            // until the resume answers OK, so a failed resume keeps it
            // exactly as typed; `running` blocks a second Enter while the
            // resume is in flight.
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                chat.draft = text.clone();
                chat.running = true;
                if chat.started.is_none() {
                    chat.started = Some(Instant::now());
                }
                chat.notice = None;
            }
            if let Some(client) = &self.client {
                let request_id =
                    client.request("session/resume", json!({ "sessionId": session_id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Resume {
                        session: session_id.clone(),
                        text: text.clone(),
                    },
                );
            } else {
                // No wire (layout tests): nothing can resume; leave the
                // session idle so Send stays usable.
                if let Some(chat) = self.sessions.get_mut(&session_id) {
                    chat.running = false;
                }
            }
            self.ensure_tick(cx);
        } else {
            // The prompt goes out now: the input cleans with it.
            self.textarea.update(cx, |s, cx| {
                s.clean(window, cx);
                s.focus(window, cx);
            });
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                chat.draft = String::new();
            }
            self.dispatch_prompt(&session_id, &text, cx);
        }
        cx.notify();
    }

    /// Send one prompt out (piece 10 step 7): the part of `send` that puts
    /// a message on the wire. No window, no textarea, no draft — it serves
    /// the first send, the resume's OK branch and the queue alike. The
    /// session goes running even with no wire (layout tests). The folder
    /// rule and the effort stay as they were (piece 10 step 6): the folder
    /// rides the created session's first prompt, the effort rides every
    /// prompt.
    fn dispatch_prompt(&mut self, session_id: &str, text: &str, cx: &mut Context<Self>) {
        let (prompt_cwd, prompt_effort) = {
            let Some(chat) = self.sessions.get(session_id) else {
                return;
            };
            let prompt_cwd = match chat.kind {
                SessionKind::Created if !chat.prompted => chat.folder.clone(),
                _ => None,
            };
            (prompt_cwd, Some(chat.effort.clone()))
        };
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.running = true;
            if chat.started.is_none() {
                chat.started = Some(Instant::now());
            }
            chat.notice = None;
        }
        if let Some(client) = &self.client {
            let prompt_id =
                client.prompt(session_id, text, prompt_cwd.as_deref(), prompt_effort.as_deref());
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.prompt_id = Some(prompt_id);
                // The folder locks with the first prompt out (piece 10 step
                // 6): the server records the session's folder then.
                chat.prompted = true;
            }
            self.pending_requests.insert(
                prompt_id,
                PendingRequest::Prompt {
                    session: session_id.to_string(),
                },
            );
        }
        self.ensure_tick(cx);
        cx.notify();
    }

    /// The `/compact` command. It cleans the textarea like a prompt, answers
    /// a session with no messages without a round trip, waits in the queue
    /// while a turn runs, and otherwise dispatches `session/compact`. A
    /// loaded session that has not resumed yet resumes first — the compact
    /// rides the resume like a prompt (piece 10 step 4b): the engine does
    /// not have the session open, and a compact that beats the resume would
    /// answer the not-open error.
    fn send_compact(
        &mut self,
        session_id: &str,
        instructions: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = match &instructions {
            Some(text) => format!("/compact {text}"),
            None => "/compact".to_string(),
        };
        // The reopened-session case (Juan's): the window restarted, the
        // session was opened from the sidebar and carries no prompt yet.
        // The compact goes through the same path as a prompt: `session/resume`
        // first, and the resume's OK branch dispatches the carried command
        // (a failed resume keeps the text and shows its error, as a prompt's
        // does). A session that runs already waits in the queue below, like
        // a message.
        let needs_resume = self
            .sessions
            .get(session_id)
            .is_some_and(|chat| {
                chat.kind == SessionKind::Loaded && !chat.resumed && !chat.running
            });
        if needs_resume {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.draft = command.clone();
                chat.running = true;
                if chat.started.is_none() {
                    chat.started = Some(Instant::now());
                }
                chat.notice = None;
            }
            if let Some(client) = &self.client {
                let request_id =
                    client.request("session/resume", json!({ "sessionId": session_id }));
                self.pending_requests.insert(
                    request_id,
                    PendingRequest::Resume {
                        session: session_id.to_string(),
                        text: command,
                    },
                );
            } else {
                // No wire (layout tests): nothing can resume; leave the
                // session idle so Send stays usable.
                if let Some(chat) = self.sessions.get_mut(session_id) {
                    chat.running = false;
                }
            }
            self.ensure_tick(cx);
            cx.notify();
            return;
        }
        // The command is sent like a prompt: the textarea cleans with it.
        self.textarea.update(cx, |s, cx| {
            s.clean(window, cx);
            s.focus(window, cx);
        });
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.draft = String::new();
            chat.repo_warning = None;
        }
        // A session with no messages has nothing to compact: the muted line
        // appears without a round trip to the engine.
        let has_messages = self
            .sessions
            .get(session_id)
            .is_some_and(|chat| chat.state.has_messages());
        if !has_messages {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                let ch = chat.state.push_notice("Nothing to compact yet".to_string());
                self.sync(session_id, ch, cx);
            }
            return;
        }
        // While a turn runs, the compact waits in the queue like a message and
        // is recognised when its turn comes.
        if self
            .sessions
            .get(session_id)
            .is_some_and(|chat| chat.running)
        {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.queue.push(command);
            }
            cx.notify();
            return;
        }
        self.dispatch_compact(session_id, instructions, cx);
    }

    /// Send `session/compact` for `session_id`, marking it running so the
    /// footer shows the elapsed time and the button reads Stop; the engine's
    /// own status notifications confirm and end it.
    fn dispatch_compact(
        &mut self,
        session_id: &str,
        instructions: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.sessions.get_mut(session_id) {
            chat.running = true;
            if chat.started.is_none() {
                chat.started = Some(Instant::now());
            }
            chat.prompt_id = None;
        }
        if let Some(client) = &self.client {
            let params = match &instructions {
                Some(text) => json!({ "sessionId": session_id, "instructions": text }),
                None => json!({ "sessionId": session_id }),
            };
            let id = client.request("session/compact", params);
            self.pending_requests.insert(
                id,
                PendingRequest::Compact {
                    session: session_id.to_string(),
                },
            );
        }
        self.ensure_tick(cx);
        cx.notify();
    }

    /// A queued line that turns out to be `/compact` dispatches the compact;
    /// anything else is a prompt. (Unknown commands are rejected at Send and
    /// never queued, so they fall through to a prompt defensively.)
    fn dispatch_queued(&mut self, session_id: &str, text: &str, cx: &mut Context<Self>) {
        match classify_send(text) {
            SendKind::Compact(instructions) => self.dispatch_compact(session_id, instructions, cx),
            _ => self.dispatch_prompt(session_id, text, cx),
        }
    }

    /// The answer to `session/compact`: one muted line in the transcript and
    /// the context figure follows the compacted size.
    fn on_compact_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session) else {
            return;
        };
        chat.running = false;
        chat.started = None;
        let (notice, after) = match (result, error) {
            (Some(result), None) => {
                let outcome = result.get("outcome").and_then(Value::as_str).unwrap_or("");
                let after = if outcome == "done" {
                    result.get("tokensAfter").and_then(Value::as_u64)
                } else {
                    None
                };
                let notice = match outcome {
                    "done" => {
                        let before = result
                            .get("tokensBefore")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        // STEP 3: figures without a priced basis are the byte
                        // fallback's estimate — the notice says "about".
                        let about = if result.get("estimated") == Some(&json!(true)) {
                            "about "
                        } else {
                            ""
                        };
                        format!(
                            "Compacted: {about}{} → {} tokens",
                            format_count(before),
                            format_count(after.unwrap_or(0))
                        )
                    }
                    "nothing" => "Nothing to compact yet".to_string(),
                    "failed" => {
                        let reason = result
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        format!("Compact failed: {reason}")
                    }
                    _ => "Compact failed: the engine returned no outcome".to_string(),
                };
                (notice, after)
            }
            (None, Some(error)) => (format!("Compact failed: {error}"), None),
            _ => ("Compact failed: no answer from the engine".to_string(), None),
        };
        if let Some(after) = after {
            chat.state.context_tokens = Some(after);
        }
        let ch = chat.state.push_notice(notice);
        self.sync(session, ch, cx);
    }

    /// A one-word `/…` that is not a known command: one muted line, and the
    /// text stays in the textarea (nothing is sent, nothing is cleared).
    fn reject_unknown_command(
        &mut self,
        session_id: &str,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session_id) else {
            return;
        };
        let ch = chat.state.push_notice(format!("Unknown command: {text}"));
        self.sync(session_id, ch, cx);
    }

    /// Piece 10 step 7: return a session's queue to the composer — the
    /// queued texts in order, then the current draft, joined with a blank
    /// line, empty parts skipped; the queue ends empty. The session on
    /// screen gets the text in the textarea; a hidden session keeps it in
    /// its draft. `window` is `Some` when the caller runs inside a window
    /// update (Stop, Escape), where `cx.update_window` on the same window
    /// fails silently, so the window is used directly; `None` defers to
    /// `cx.update_window`, which works from the event pump's paths.
    fn return_queue_to_draft(
        &mut self,
        session_id: &str,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let queued = match self.sessions.get_mut(session_id) {
            Some(chat) if !chat.queue.is_empty() => std::mem::take(&mut chat.queue),
            // Nothing queued: the composer keeps what it has.
            _ => return,
        };
        let is_active = self.active.as_deref() == Some(session_id);
        // The current draft joins last: on screen it lives in the textarea,
        // hidden it lives in the chat.
        let mut parts = queued;
        let draft = if is_active {
            self.textarea.read(cx).value().to_string()
        } else {
            self.sessions
                .get_mut(session_id)
                .map(|chat| std::mem::take(&mut chat.draft))
                .unwrap_or_default()
        };
        parts.push(draft);
        let text = parts
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if is_active {
            let textarea = self.textarea.clone();
            if let Some(window) = window {
                textarea.update(cx, |s, cx| {
                    s.set_value(text, window, cx);
                    s.focus(window, cx);
                });
            } else {
                let window_handle = self.window_handle;
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    textarea.update(cx, |s, cx| {
                        s.set_value(text, window, cx);
                        s.focus(window, cx);
                    });
                });
            }
        } else {
            if let Some(chat) = self.sessions.get_mut(session_id) {
                chat.draft = text;
            }
        }
        cx.notify();
    }

    /// "New session" (piece 10 step 4b): a fresh `session-<uuid>` chat on
    /// screen with an empty draft. The transcript stays empty until the
    /// first message; the row appears in the sidebar once the list refresh
    /// brings it back.
    fn new_session(&mut self, cx: &mut Context<Self>) {
        let id = new_session_id();
        // Piece 10 step 6: a new session inherits the folder and the effort
        // of the session on screen; with none on screen it starts with the
        // view's default effort.
        let (folder, effort) = self
            .active
            .as_deref()
            .and_then(|id| self.sessions.get(id))
            .map(|chat| (chat.folder.clone(), chat.effort.clone()))
            .unwrap_or((None, self.default_effort.clone()));
        // The 2026-12-22 audit: a new session that inherits a folder uses
        // it, so it becomes the last folder used.
        if let Some(folder) = folder.as_deref() {
            last_folder::remember(folder);
        }
        let chat = SessionChat::new(
            ChatState::new(self.cwd.clone()),
            SessionKind::Created,
            folder,
            effort,
        );
        self.sessions.insert(id.clone(), chat);
        self.activate(&id, cx);
        // Refresh rule (piece 10 step 4b): a new session refreshes the list.
        self.request_list();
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

    /// A sidebar row was clicked (piece 10 step 4b). A session whose log was
    /// never folded in loads it with `session/events`; the transcript shows
    /// empty until the answer lands. The session's own draft returns to the
    /// textarea.
    fn open_session(&mut self, id: &str, cx: &mut Context<Self>) {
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
    /// three refresh points of piece 10 step 4b. No polling.
    fn request_list(&mut self) {
        if let Some(client) = &self.client {
            // Piece 10 step 6: the list spans every folder — no cwd filter,
            // the sidebar shows all of the server's sessions.
            let id = client.request("session/list", json!({}));
            self.pending_requests.insert(id, PendingRequest::List);
        }
    }

    /// Stop (piece 10 step 7 rule 4): return the queue to the composer,
    /// then interrupt the running turn. `window` is the caller's, used
    /// directly because this runs inside a window update where
    /// `cx.update_window` on the same window fails silently.
    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session_id) = self.active.clone() {
            self.return_queue_to_draft(&session_id, Some(window), cx);
        }
        self.interrupt_active(cx);
    }

    /// The interrupt half of `stop` (piece 10 step 7 rule 6 shares it with
    /// "Send now"). Stop acts on the session on screen only (piece 10 step
    /// 4b).
    fn interrupt_active(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.active.clone() else {
            return;
        };
        let running = self
            .sessions
            .get(&session_id)
            .is_some_and(|chat| chat.running);
        if running {
            if let Some(client) = &self.client {
                let request_id = client.interrupt(&session_id);
                self.pending_requests.insert(request_id, PendingRequest::Interrupt);
            }
            // An interrupt makes the server reject a pending approval
            // (the waiter fails closed); cancel the card now so it never
            // waits on an answer that can no longer arrive. The server's
            // `aborted` turn/end confirms it (piece 10 step 3).
            if let Some(chat) = self.sessions.get_mut(&session_id) {
                let mut ch = Changes::default();
                chat.state.cancel_pending_approvals(&mut ch);
                if !ch.approvals_changed.is_empty() {
                    cx.notify();
                }
            }
            // The server ends the turn with an interrupted assistant message
            // and an `idle` status; the UI follows those.
        }
    }

    /// Piece 10 step 7 rule 6: "Send now" on a queue row — the row moves to
    /// the front and the running turn is interrupted, so the next idle
    /// sends it. The rest of the queue stays put; it is NOT returned to the
    /// composer. The interrupt code is shared with `stop`.
    fn send_now(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if let Some(chat) = self.sessions.get_mut(&active) {
            if let Some(text) = chat.queue.get(index).cloned() {
                chat.queue.remove(index);
                chat.queue.insert(0, text);
            }
        }
        self.interrupt_active(cx);
        cx.notify();
    }

    /// Piece 10 step 7 rule 7: "x" on a queue row removes it.
    fn drop_queued(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(active) = self.active.clone() else {
            return;
        };
        if let Some(chat) = self.sessions.get_mut(&active) {
            if index < chat.queue.len() {
                chat.queue.remove(index);
            }
        }
        cx.notify();
    }

    fn on_stop(&mut self, _action: &Stop, window: &mut Window, cx: &mut Context<Self>) {
        self.stop(window, cx);
    }

    /// Escape propagated out of the focused input (nothing to dismiss):
    /// stop the running turn.
    fn on_input_escape(
        &mut self,
        _action: &InputEscape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop(window, cx);
    }

    /// Answer the approval card at `index` (piece 10 step 3). "Allow once"
    /// ignores clicks within 500 ms of the card appearing — a click landing
    /// right as the card shows up is a misclick; Deny has no guard. The
    /// state refuses a second answer for the same request, and the client
    /// guards duplicates on the wire. Afterwards the keyboard goes back to
    /// the input, so Enter and Space can never re-trigger a button.
    fn answer_approval(
        &mut self,
        index: usize,
        allow: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if allow {
            let shown_at = self
                .active_chat()
                .and_then(|chat| chat.approval_shown_at.get(&index).copied())
                .unwrap_or_else(Instant::now);
            if shown_at.elapsed() < Duration::from_millis(500) {
                return;
            }
        }
        let Some(request_id) = self
            .active_chat()
            .and_then(|chat| chat.state.items.get(index))
            .and_then(|item| item.approval.as_ref())
            .map(|card| card.request_id)
        else {
            return;
        };
        let answered = self
            .active_chat_mut()
            .is_some_and(|chat| chat.state.answer_approval(request_id, allow));
        if !answered {
            return; // already answered or cancelled: nothing goes out
        }
        if let Some(client) = &self.client {
            client.answer(request_id, allow);
        }
        // Keep the keyboard in the input: a clicked button must not hold
        // focus, or Enter/Space would fire it again.
        self.textarea.update(cx, |s, cx| s.focus(window, cx));
        // The card's verdict clears the row's approval dot (piece 10 step
        // 4b).
        if let Some(active) = self.active.clone() {
            self.refresh_row(&active);
        }
        cx.notify();
    }

    /// Fold one server message into the state. Returns whether a new
    /// pending approval card appeared, so the pump can raise the window's
    /// attention hint for it.
    fn on_server_msg(&mut self, msg: ServerMsg, cx: &mut Context<Self>) -> bool {
        match msg {
            ServerMsg::Response { id, result, error } => {
                if id == self.init_id {
                    self.initialized = error.is_none();
                    if let Some(active) = self.active.clone() {
                        let ch = {
                            let chat = self.ensure_session(&active);
                            match error {
                                Some(e) => chat.state.apply(AppMsg::Init(Err(e))),
                                None => {
                                    chat.state.apply(AppMsg::Init(Ok(result.unwrap_or_default())))
                                }
                            }
                        };
                        self.sync(&active, ch, cx);
                    }
                } else if let Some(pending) = self.pending_requests.remove(&id) {
                    match pending {
                        PendingRequest::Prompt { session } => {
                            self.on_prompt_response(&session, result, error, cx)
                        }
                        PendingRequest::Resume { session, text } => {
                            self.on_resume_response(&session, text, error, cx)
                        }
                        PendingRequest::Events { session } => {
                            self.on_events_response(&session, result, error, cx)
                        }
                        PendingRequest::List => self.on_list_response(result, cx),
                        PendingRequest::Interrupt => {}
                        PendingRequest::Compact { session } => {
                            self.on_compact_response(&session, result, error, cx)
                        }
                    }
                }
                // Interrupt acks need no handling: the server ends the turn
                // with an `idle` status like any other end.
                false
            }
            ServerMsg::Notification { method, params } => {
                match method.as_str() {
                "session.status" => {
                    // Every notification carries the session it belongs to
                    // (piece 10 step 4b); without an id there is nothing to
                    // route.
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let status = params
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        match status.as_str() {
                            "running" => {
                                chat.running = true;
                                if chat.started.is_none() {
                                    chat.started = Some(Instant::now());
                                }
                            }
                            "idle" => {
                                chat.running = false;
                                chat.started = None;
                            }
                            _ => {}
                        }
                        chat.state.apply(AppMsg::Status(status.clone()))
                    };
                    match status.as_str() {
                        "running" => self.ensure_tick(cx),
                        "idle" => {
                            if !self.active_running() {
                                self.stop_tick();
                            }
                            // Piece 10 step 7, rules 2 and 3: the queue lives
                            // in the window, not the engine. A failed turn
                            // returns the queue to the composer instead of
                            // dispatching; otherwise one queued message goes
                            // out per idle, in order, also for a session that
                            // is not on screen. A `prompt_id` still set means
                            // this idle is older than the prompt just sent
                            // (the server sends one after a resume), so
                            // nothing dispatches.
                            let failed = self
                                .sessions
                                .get(&session_id)
                                .is_some_and(|chat| chat.state.last_turn_failed);
                            if failed {
                                self.return_queue_to_draft(&session_id, None, cx);
                            } else if let Some(text) = self
                                .sessions
                                .get_mut(&session_id)
                                .and_then(|chat| {
                                    if !chat.queue.is_empty() && chat.prompt_id.is_none() {
                                        Some(chat.queue.remove(0))
                                    } else {
                                        None
                                    }
                                })
                            {
                                self.dispatch_queued(&session_id, &text, cx);
                            }
                            // Turn end (piece 10 step 4b): the sidebar list
                            // refreshes, no polling.
                            self.request_list();
                        }
                        _ => {}
                    }
                    self.sync(&session_id, ch, cx);
                }
                "session.event" => {
                    if let Some(env) = params.get("event") {
                        let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                            return false;
                        };
                        let session_id = raw.to_string();
                        let (ch, started) = {
                            let chat = self.ensure_session(&session_id);
                            let ch = chat.state.apply(AppMsg::Event(env.clone()));
                            // The turn's start mark, read before the idle
                            // status clears it: `turn/end` precedes the idle
                            // on the wire (serve.rs `mark_idle`).
                            (ch, chat.started)
                        };
                        self.sync(&session_id, ch, cx);
                        self.note_live_event(&session_id, env, started, cx);
                    }
                }
                // Piece 11: the turn's file changes. The notification carries
                // the session id and the change report; it lands at the end of
                // that session's transcript, where the turn just ended.
                "session.changes" => {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        chat.state.apply(AppMsg::SessionChanges(params.clone()))
                    };
                    self.sync(&session_id, ch, cx);
                }
                "session.delta" => {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    let step = params.get("step").and_then(Value::as_u64).unwrap_or(0);
                    let kind = params
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let text = params
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let (ch, effect) = {
                        let chat = self.ensure_session(&session_id);
                        chat.state.apply_delta(step, &kind, &text)
                    };
                    self.sync_delta(&session_id, ch, effect, cx);
                }
                _ => {}
                }
                false
            }
            ServerMsg::Request { id, method, params } => {
                // The one server-initiated request of this step: an
                // approval. The card lands at the end of that session's
                // transcript, where the tool call it guards is about to
                // appear; the answer goes back on the same id (piece 10
                // step 3). Session routing (piece 10 step 4b): a card that
                // lands in a session that is not on screen sets that row's
                // dot instead of scrolling the visible transcript.
                if method == "approval/request" {
                    let Some(raw) = params.get("sessionId").and_then(Value::as_str) else {
                        return false;
                    };
                    let session_id = raw.to_string();
                    // The command the notification would carry, read before
                    // `params` moves into the state: the request's target,
                    // never the call's arguments.
                    let command = notify::approval_command(&params);
                    let ch = {
                        let chat = self.ensure_session(&session_id);
                        chat.state.apply(AppMsg::ApprovalRequest { id, params })
                    };
                    let approval_shown = ch.approval_shown;
                    self.sync(&session_id, ch, cx);
                    if approval_shown {
                        // One notification per new card: a repeated request
                        // id does not set `approval_shown`, so the same ask
                        // never notifies twice.
                        self.notify(NotifyEvent::ApprovalNeeded { command }, cx);
                    }
                    return approval_shown;
                }
                false
            }
            ServerMsg::Died { reason } => {
                if let Some(client) = &self.client {
                    let tail = client.stderr_tail();
                    for chat in self.sessions.values_mut() {
                        chat.state.stderr_tail = tail.clone();
                    }
                }
                for chat in self.sessions.values_mut() {
                    chat.running = false;
                    chat.started = None;
                }
                self.stop_tick();
                // Piece 10 step 7 rule 5: the server is gone — every queue
                // returns to its composer (the on-screen one to the textarea,
                // hidden ones to their drafts). Nothing can dispatch anymore.
                let queued: Vec<String> = self.sessions.keys().cloned().collect();
                for session_id in queued {
                    self.return_queue_to_draft(&session_id, None, cx);
                }
                if let Some(active) = self.active.clone() {
                    let ch = {
                        let chat = self.ensure_session(&active);
                        chat.state.apply(AppMsg::Died { reason })
                    };
                    self.sync(&active, ch, cx);
                }
                // The engine died: the error banner shows it on screen;
                // this is for when the window is not looked at.
                self.notify(NotifyEvent::EngineDied, cx);
                false
            }
        }
    }

    /// Notifications from a live `session.event` (the "notifications and
    /// desktop icon" task): the turn's end and the automatic continues.
    /// Only this branch — opening a session from the sidebar folds its log
    /// through `on_events_response`, which never notifies — so past turns
    /// of an opened session say nothing. `started` is the session's turn
    /// start mark, read before the idle status clears it.
    fn note_live_event(
        &mut self,
        session: &str,
        env: &Value,
        started: Option<Instant>,
        cx: &mut Context<Self>,
    ) {
        if env.get("type").and_then(Value::as_str) == Some("turn/end") {
            let kind = env
                .get("data")
                .and_then(|data| data.get("reason"))
                .and_then(|reason| reason.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let title = self.session_title(session);
            let elapsed = started.map(|start| start.elapsed());
            // An unknown reason kind says nothing rather than guessing;
            // the user's stop (`aborted`/`interrupted`) decides to none.
            if let Some(event) = notify::turn_end_event(kind, title, elapsed) {
                self.notify(event, cx);
            }
        } else if let Some(event) = notify::auto_continue_event(env) {
            // An automatic continue: the decision is made, nothing is sent.
            self.notify(event, cx);
        }
    }

    /// The decision, the send and the log (the "notifications GNOME
    /// keeps" task): [`notify::notify_event`] is the whole path — event +
    /// window active -> notification, send, and one line per event in
    /// serve.log (time, event kind, window active, sent or not,
    /// notify-send's exit code and stderr). An active state that cannot
    /// be read is `Unknown`: the window is treated as not active and the
    /// log says "unknown".
    fn notify(&mut self, event: NotifyEvent, cx: &mut Context<Self>) {
        let active = match cx.update_window(self.window_handle, |_, window, _| {
            window.is_window_active()
        }) {
            Ok(true) => notify::ActiveState::Active,
            Ok(false) => notify::ActiveState::Inactive,
            Err(_) => notify::ActiveState::Unknown,
        };
        notify::notify_event(&event, active);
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

    /// Fold non-delta changes into the session's entities. The scroller and
    /// text states follow the session that is on screen: a background
    /// session's transcript updates its own state but never the visible
    /// list (piece 10 step 4b).
    fn sync(&mut self, session: &str, ch: Changes, cx: &mut Context<Self>) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                // Create markdown states for new assistant-text rows before
                // the list renders them.
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            let text = chat.state.items[idx].text.clone();
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        // Start the card's click guard from the moment it
                        // appears (piece 10 step 3).
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        for idx in ch.finalized {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    let text = chat.state.items[idx].text.clone();
                    ts.update(cx, |s, cx| s.set_text(&text, cx));
                }
            }
        }
        for idx in ch.cleared {
            if let Some(chat) = self.sessions.get_mut(session) {
                if let Some(ts) = chat.text_states.get(&idx).cloned() {
                    ts.update(cx, |s, cx| s.set_text("", cx));
                }
            }
        }
        if is_active && ch.approval_shown {
            // The new card sits at the end of the list: follow it even when
            // the user had scrolled up to read older messages.
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // Piece 11: a file-changes card landed at the end of the turn;
        // follow the end so the card is on screen. No attention request:
        // the card needs no answer.
        if is_active && ch.changes_shown {
            self.scroller.update(cx, |s, cx| s.scroll_to_end(cx));
        }
        // tools_changed / status / error: the notify below redraws them.
        self.refresh_row(session);
        cx.notify();
    }

    /// Fold a delta's changes: append new rows, push streamed text, and
    /// re-measure the rows whose height just grew (the GPUI list does not
    /// re-measure changed heights on its own).
    fn sync_delta(
        &mut self,
        session: &str,
        ch: Changes,
        effect: DeltaEffect,
        cx: &mut Context<Self>,
    ) {
        let is_active = self.active.as_deref() == Some(session);
        if ch.appended > 0 {
            if let Some(chat) = self.sessions.get_mut(session) {
                let start = chat.state.items.len() - ch.appended;
                for idx in start..chat.state.items.len() {
                    match chat.state.items[idx].kind {
                        ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                            let text = chat.state.items[idx].text.clone();
                            let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                            chat.text_states.insert(idx, ts);
                        }
                        ItemKind::Approval => {
                            chat.approval_shown_at
                                .entry(idx)
                                .or_insert_with(Instant::now);
                        }
                        _ => {}
                    }
                }
            }
            if is_active {
                self.scroller.update(cx, |s, cx| s.append(ch.appended, cx));
            }
        }
        let mut remeasure: Vec<usize> = Vec::new();
        match effect {
            DeltaEffect::Text {
                index,
                text,
                created,
            } => {
                if !created {
                    // The state was created with the first delta's text
                    // already in it; later deltas push.
                    if let Some(chat) = self.sessions.get_mut(session) {
                        if let Some(ts) = chat.text_states.get(&index).cloned() {
                            let text = text.clone();
                            ts.update(cx, |s, cx| s.push_str(&text, cx));
                        }
                    }
                }
                remeasure.push(index);
            }
            DeltaEffect::Reasoning { index } => remeasure.push(index),
            DeltaEffect::Reset { indices } => {
                if let Some(chat) = self.sessions.get_mut(session) {
                    for idx in &indices {
                        if let Some(ts) = chat.text_states.get(idx).cloned() {
                            ts.update(cx, |s, cx| s.set_text("", cx));
                        }
                    }
                }
                remeasure.extend(indices);
            }
            DeltaEffect::Ignored => {}
        }
        // Only the visible transcript needs re-measuring (piece 10 step
        // 4b): a background session's rows grow in their own state.
        if is_active {
            for idx in remeasure {
                self.scroller.update(cx, |s, cx| {
                    s.remeasure_items(idx..idx + 1, cx);
                });
            }
        }
        self.refresh_row(session);
        cx.notify();
    }

    /// A prompt's response (piece 10 step 4b).
    fn on_prompt_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let failed = error.is_some();
        let ch = {
            let Some(chat) = self.sessions.get_mut(session) else {
                return;
            };
            chat.prompt_id = None;
            match error {
                Some(e) => {
                    chat.running = false;
                    chat.started = None;
                    chat.state.apply(AppMsg::PromptAck(Err(e)))
                }
                None => chat.state.apply(AppMsg::PromptAck(Ok(result.unwrap_or_default()))),
            }
        };
        if failed && !self.active_running() {
            // A failed prompt ends the visible turn: the footer tick stops
            // (piece 10 step 3). A background session's failure never stops
            // the visible turn's tick.
            self.stop_tick();
        }
        // Piece 10 step 7 rule 5: a failed prompt returns the queue to the
        // composer — the turn never started, so the queued text is the
        // user's to keep.
        if failed {
            self.return_queue_to_draft(session, None, cx);
        }
        self.sync(session, ch, cx);
    }

    /// The resume of a `Loaded` session answered (piece 10 step 4b). On OK
    /// the carried text goes out now — a prompt, or a `/compact` command (the
    /// reopened-session compact) — and the textarea cleans with it; on error
    /// the turn never starts: the draft stays exactly as typed and a muted
    /// line explains why.
    fn on_resume_response(
        &mut self,
        session: &str,
        text: String,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(error) = error else {
            if let Some(chat) = self.sessions.get_mut(session) {
                chat.resumed = true;
                chat.notice = None;
            }
            // The prompt goes out now: the input cleans with it.
            let textarea = self.textarea.clone();
            let window_handle = self.window_handle;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                textarea.update(cx, |s, cx| {
                    s.clean(window, cx);
                    s.focus(window, cx);
                });
            });
            if let Some(chat) = self.sessions.get_mut(session) {
                chat.draft = String::new();
            }
            // Piece 10 step 7: the carried text goes out through the shared
            // dispatch. A loaded session never carries a folder (it runs
            // where its log says), and the prompt carries the session's
            // effort (piece 10 step 6). The dispatch recognises a carried
            // `/compact` (the reopened-session compact, STEP 1) and sends it
            // as a compaction, not as a prompt.
            self.dispatch_queued(session, &text, cx);
            self.refresh_row(session);
            return;
        };
        // Resume failed: the draft stays in the textarea and the session
        // stays idle, so the user can fix and retry (piece 10 step 4b).
        if let Some(chat) = self.sessions.get_mut(session) {
            chat.running = false;
            chat.started = None;
            chat.notice = Some(format!("Could not resume the session: {error}"));
        }
        if !self.active_running() {
            self.stop_tick();
        }
        self.refresh_row(session);
        cx.notify();
    }

    /// The log of a `Loaded` session arrived (piece 10 step 4b): fold its
    /// events into the state, build the transcript's markdown states, and —
    /// when the session is on screen — rebuild the list and sit at the
    /// bottom.
    fn on_events_response(
        &mut self,
        session: &str,
        result: Option<Value>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.sessions.get_mut(session) else {
            return;
        };
        chat.loaded = true;
        match error {
            Some(e) => {
                chat.notice = Some(format!("Could not open the session log: {e}"));
            }
            None => {
                chat.notice = None;
                let events = result
                    .as_ref()
                    .and_then(|r| r.get("events"))
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // Piece 10 step 6: the session's effort is the last
                // `request/header` the log recorded; a log without one
                // keeps the inherited effort.
                let mut logged_effort = None;
                for env in &events {
                    if env.get("type").and_then(Value::as_str) != Some("request/header") {
                        continue;
                    }
                    if let Some(effort) = env
                        .get("data")
                        .and_then(|data| data.get("header"))
                        .and_then(|header| header.get("config"))
                        .and_then(|config| config.get("reasoningEffort"))
                        .and_then(Value::as_str)
                    {
                        logged_effort = Some(effort.to_string());
                    }
                }
                 if let Some(effort) = logged_effort {
                     chat.effort = effort;
                 }
                 // Piece 11: fold the log, marking where each turn ended so
                 // the saved change reports can be interleaved after the turn
                 // they belong to.
                 let mut turn_ends: Vec<(u64, usize)> = Vec::new();
                 for env in &events {
                     chat.state.apply(AppMsg::Event(env.clone()));
                     if env.get("type").and_then(Value::as_str) == Some("turn/end") {
                         if let Some(turn) = env
                             .get("data")
                             .and_then(|data| data.get("turn"))
                             .and_then(Value::as_u64)
                         {
                             turn_ends.push((turn, chat.state.items.len()));
                         }
                     }
                 }
                 // Piece 11: the saved reports beside the log. Each lands at
                 // the end of its turn; a report whose turn never closed (a
                 // turn the log has no `turn/end` for) goes to the end of the
                 // transcript. A report that parses to no files shows nothing.
                 let reports: Vec<Value> = result
                     .as_ref()
                     .and_then(|r| r.get("changes"))
                     .and_then(Value::as_array)
                     .cloned()
                     .unwrap_or_default();
                 for report in reports {
                     let Some(changes) = parse_turn_changes(&report) else {
                         continue;
                     };
                     let idx = turn_ends
                         .iter()
                         .rev()
                         .find(|(turn, _)| *turn == changes.turn)
                         .map(|(_, idx)| *idx)
                         .unwrap_or(chat.state.items.len());
                     chat.state.items.insert(
                         idx,
                         Item {
                             kind: ItemKind::FileChanges,
                             text: String::new(),
                             tool: None,
                             open: false,
                             approval: None,
                             changes: Some(changes),
                         },
                     );
                 }
             }
         }
        // The transcript's markdown states and approval guards follow the
        // folded items.
        let count = chat.state.items.len();
        for idx in 0..count {
            match chat.state.items[idx].kind {
                ItemKind::AssistantText if !chat.text_states.contains_key(&idx) => {
                    let text = chat.state.items[idx].text.clone();
                    let ts = cx.new(|cx| TextViewState::markdown(&text, cx));
                    chat.text_states.insert(idx, ts);
                }
                ItemKind::Approval => {
                    chat.approval_shown_at
                        .entry(idx)
                        .or_insert_with(Instant::now);
                }
                _ => {}
            }
        }
        let is_active = self.active.as_deref() == Some(session);
        if is_active {
            self.scroller.update(cx, |s, cx| {
                s.reset(count, cx);
                s.scroll_to_end(cx);
            });
        }
        cx.notify();
    }

    /// The session list arrived (piece 10 step 4b): replace the rows, then
    /// re-apply the live dots from the sessions this view knows about.
    fn on_list_response(&mut self, result: Option<Value>, cx: &mut Context<Self>) {
        let items = result
            .as_ref()
            .and_then(|r| r.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            let Some(id) = item.get("sessionId").and_then(Value::as_str) else {
                continue;
            };
            // Sidebar task step 2: the row's text is the engine's `label`
            // (what the session did). The `title` stays on the wire as a
            // fallback for an older server that does not send `label`.
            let label = item
                .get("label")
                .and_then(Value::as_str)
                .or_else(|| item.get("title").and_then(Value::as_str))
                .unwrap_or("untitled");
            let cwd = item.get("cwd").and_then(Value::as_str).unwrap_or("");
            let updated = item
                .get("updatedAt")
                .and_then(Value::as_u64)
                .or_else(|| item.get("createdAt").and_then(Value::as_u64))
                .unwrap_or(0);
            let last_end = item
                .get("lastEnd")
                .and_then(Value::as_str)
                .unwrap_or("open")
                .to_string();
            let worked_ms = item.get("workedMs").and_then(Value::as_u64).unwrap_or(0);
            let turns = item.get("turns").and_then(Value::as_u64).unwrap_or(0);
            let files_changed = item.get("filesChanged").and_then(Value::as_u64);
            let added = item.get("added").and_then(Value::as_u64);
            let removed = item.get("removed").and_then(Value::as_u64);
            rows.push(SessionRow {
                id: id.to_string(),
                label: label.to_string(),
                cwd: cwd.to_string(),
                updated,
                running: false,
                waiting_approval: false,
                last_end,
                worked_ms,
                turns,
                files_changed,
                added,
                removed,
            });
        }
        // Live dots: the sessions this view already knows (piece 10 step
        // 4b) carry their own status and approval state.
        for row in &mut rows {
            if let Some(chat) = self.sessions.get(&row.id) {
                row.running = chat.running;
                row.waiting_approval = chat.state.waiting_for_approval();
            }
        }
        self.rows = rows;
        cx.notify();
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

    fn toggle_reasoning(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.state.toggle_reasoning(index);
        }
        cx.notify();
    }

    /// Piece 11: fold or unfold the file-changes card at `index`.
    fn toggle_changes_card(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            chat.state.toggle_changes_card(index);
        }
        cx.notify();
    }

    /// Piece 11: unfold one file's diff inside the card at `item_index`.
    /// Clicking the file whose diff is already open closes it; clicking a
    /// different file switches to it. A card shows one diff at a time, so
    /// scrolling a large diff stays cheap.
    fn toggle_diff_file(&mut self, item_index: usize, file_index: usize, cx: &mut Context<Self>) {
        if let Some(chat) = self.active_chat_mut() {
            let open = chat.open_diff_file.entry(item_index).or_insert(file_index);
            if *open == file_index {
                chat.open_diff_file.remove(&item_index);
            } else {
                *open = file_index;
            }
        }
        cx.notify();
    }

    // ── Draggable widths (sidebar task step 3) ───────────────────────────
    //
    // The reading column and the sidebar each carry one width the user drags
    // with a handle. The widths are pure numbers resolved from the saved
    // preference and the window size (`resolve_reading_width`,
    // `resolve_sidebar_width`); a drag advances the preference through
    // `apply_width_drag`. Nothing here stores a half-drawn layout: the view
    // holds the preference, the render resolves it, and a release writes it
    // to layout.json.

    /// The reading column's text width to draw now (sidebar task step 3):
    /// the preference resolved against the chat area width from the last
    /// frame's probe. Rows, the panel, the task line and the composer all
    /// read this one value. A missing probe (the first frame) means "roomy",
    /// so the preference or the default shows unclamped.
    fn current_reading_width(&self) -> f32 {
        let chat_width = self
            .bounds_probe
            .borrow()
            .get("chat-column")
            .map(|b| f32::from(b.size.width))
            .unwrap_or(f32::MAX);
        resolve_reading_width(chat_width, self.reading_width_pref)
    }

    /// The reading panel width to draw: the text width plus the 48 px gutter
    /// (sidebar task step 3).
    fn current_reading_panel_width(&self) -> f32 {
        self.current_reading_width() + theme::READING_PANEL_GUTTER
    }

    /// The sidebar width to draw now (sidebar task step 3): the preference
    /// resolved against the window width, so the chat area keeps its floor
    /// when the window allows it.
    fn current_sidebar_width(&self, window: &Window) -> f32 {
        resolve_sidebar_width(f32::from(window.bounds().size.width), self.sidebar_width_pref)
    }

    /// Begin a width drag on `handle` at pointer x `origin_x` (sidebar task
    /// step 3). The limits are computed here, from the widths drawn now, so
    /// a window resize mid-drag cannot break the clamp; `moved` stays false
    /// until the pointer actually travels, so a plain click saves nothing.
    fn begin_width_drag(
        &mut self,
        handle: WidthHandle,
        origin_x: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let (start_width, max_width) = match handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                let chat_width = self
                    .bounds_probe
                    .borrow()
                    .get("chat-column")
                    .map(|b| f32::from(b.size.width))
                    .unwrap_or(f32::MAX);
                let max = theme::READING_WIDTH_MIN.max(chat_width - theme::READING_EDGE_BUDGET);
                (self.current_reading_width(), max)
            }
            WidthHandle::Sidebar => {
                let window_width = f32::from(window.bounds().size.width);
                let room = window_width - theme::CHAT_MIN_WIDTH;
                // The chat floor wins over the sidebar ceiling only when the
                // window cannot afford either; then the sidebar keeps its
                // minimum and the chat takes the rest.
                let max = if room < theme::SIDEBAR_WIDTH_MIN {
                    theme::SIDEBAR_WIDTH_MIN
                } else {
                    theme::SIDEBAR_WIDTH_MAX.min(room)
                };
                (self.current_sidebar_width(window), max)
            }
        };
        self.width_drag = Some(WidthDrag {
            handle,
            start_width,
            origin_x,
            applied_x: origin_x,
            max_width: max_width.max(handle.min_width()),
            moved: false,
        });
        cx.notify();
    }

    /// Advance the drag in flight to pointer x `x` (sidebar task step 3).
    /// Called from the root's mouse move listener while the left button is
    /// pressed. The width the drag reaches becomes the preference right
    /// away — the render follows it every frame — and `moved` latches so the
    /// release knows whether to save.
    fn move_width_drag(&mut self, x: f32, cx: &mut Context<Self>) {
        let Some(drag) = self.width_drag else {
            return;
        };
        let (width, applied_x) = apply_width_drag(&drag, x, drag.handle.min_width());
        let mut drag = drag;
        drag.applied_x = applied_x;
        drag.moved = true;
        self.width_drag = Some(drag);
        match drag.handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                self.reading_width_pref = Some(width)
            }
            WidthHandle::Sidebar => self.sidebar_width_pref = Some(width),
        }
        cx.notify();
    }

    /// End the drag in flight (sidebar task step 3): when the pointer moved,
    /// the width it reached is saved to layout.json. A press without
    /// movement — a plain click on a handle — saves nothing, as in dsh.
    fn end_width_drag(&mut self, cx: &mut Context<Self>) {
        let moved = self.width_drag.as_ref().is_some_and(|d| d.moved);
        self.width_drag = None;
        if moved {
            layout::save(&layout::Layout {
                reading_width: self.reading_width_pref,
                sidebar_width: self.sidebar_width_pref,
            });
        }
        cx.notify();
    }

    /// Double click on a handle (sidebar task step 3): restore that width's
    /// default and save it, ending any drag in flight without saving it.
    fn restore_width_default(&mut self, handle: WidthHandle, cx: &mut Context<Self>) {
        self.width_drag = None;
        let width = handle.default_width();
        match handle {
            WidthHandle::ReadingLeft | WidthHandle::ReadingRight => {
                self.reading_width_pref = Some(width)
            }
            WidthHandle::Sidebar => self.sidebar_width_pref = Some(width),
        }
        layout::save(&layout::Layout {
            reading_width: self.reading_width_pref,
            sidebar_width: self.sidebar_width_pref,
        });
        cx.notify();
    }

    /// The root's mouse move listener (sidebar task step 3): while a width
    /// drag is in flight and the left button is pressed, advance it to the
    /// pointer. The root is full window, so this sees the move wherever the
    /// pointer is — the drag does not depend on staying over the handle.
    fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() && event.pressed_button == Some(MouseButton::Left) {
            self.move_width_drag(f32::from(event.position.x), cx);
        }
    }

    /// The root's mouse up listener (sidebar task step 3): the drag ends
    /// here — the width it reached is saved when the pointer moved.
    fn on_root_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() {
            self.end_width_drag(cx);
        }
    }

    /// The root's mouse down listener (sidebar task step 3): a press
    /// anywhere ends a drag left in flight — released outside the window,
    /// say — saving it when the pointer moved. The handles stop propagation
    /// on their own presses, so this never ends the drag a handle just
    /// started.
    fn on_root_mouse_down(
        &mut self,
        _event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.width_drag.is_some() {
            self.end_width_drag(cx);
        }
    }

    /// The drag handle element (sidebar task step 3): a ~10 px strip with
    /// the column-resize cursor on the edge it resizes, showing a thin cyan
    /// line on that edge while hovered or dragged. The reading column's left
    /// handle sits on the left and lights its right side; the right handle
    /// and the sidebar's sit on the right and light their left side. A
    /// press starts the drag, a double click restores the default; the
    /// press stops propagation so the root's own mouse down listener does
    /// not end the drag it just started.
    fn width_handle(&self, handle: WidthHandle, weak: &WeakEntity<ChatView>) -> Div {
        let active = self.width_drag.is_some_and(|d| d.handle == handle)
            || self.width_hover == Some(handle);
        let strip_weak = weak.clone();
        let hover_weak = weak.clone();
        let line_on_right = handle == WidthHandle::ReadingLeft;
        let line: AnyElement = if active {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(2.))
                .bg(theme::nn_cyan())
                .when(line_on_right, |d| d.right_0())
                .when(!line_on_right, |d| d.left_0())
                .into_any_element()
        } else {
            // Inactive: an empty element, so the strip stays invisible
            // until the pointer hovers it or a drag lights it.
            div().into_any_element()
        };
        // The strip: a positioned, cursor-styled div. The hover listener is
        // the imperative one (plain Div has no fluent on_hover — only
        // Stateful wrappers do), the press listener the fluent one.
        let mut strip = div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(10.))
            .when(line_on_right, |d| d.left_0())
            .when(!line_on_right, |d| d.right_0())
            .cursor(CursorStyle::ResizeLeftRight);
        strip.interactivity().on_hover(move |hovered, _window, cx| {
            if let Some(view) = hover_weak.upgrade() {
                view.update(cx, |view, cx| {
                    view.width_hover = if *hovered {
                        Some(handle)
                    } else if view.width_hover == Some(handle) {
                        None
                    } else {
                        view.width_hover
                    };
                    cx.notify();
                });
            }
        });
        strip = strip.on_mouse_down(MouseButton::Left, move |event, window, cx| {
            if let Some(view) = strip_weak.upgrade() {
                view.update(cx, |view, cx| {
                    if event.click_count >= 2 {
                        view.restore_width_default(handle, cx);
                    } else {
                        view.begin_width_drag(
                            handle,
                            f32::from(event.position.x),
                            window,
                            cx,
                        );
                    }
                });
            }
            // The root's own mouse down listener ends a drag in flight;
            // it must not end the one this press just started.
            cx.stop_propagation();
        });
        strip.child(line)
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

        // The title bar and the footer follow the session on screen: the
        // session's own folder (piece 10 step 6 — picked, inherited, or
        // from its sidebar row), else the row's cwd when the list knows it,
        // else the app's own cwd.
        let folder_cwd = {
            let chat_folder = self
                .active_chat()
                .and_then(|chat| chat.folder.clone());
            let row_cwd = self
                .active
                .as_deref()
                .and_then(|id| self.rows.iter().find(|row| row.id == id))
                .map(|row| row.cwd.clone())
                .filter(|cwd| !cwd.is_empty());
            chat_folder.or(row_cwd).unwrap_or_else(|| self.cwd.clone())
        };
        let folder = folder_name(&folder_cwd);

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
                        let gap = row_gap(view.active_items(), index);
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

        // The kit title bar (Juan 2026-12-18): the sidebar toggle, the folder
        // name as the label, and working minimize/maximize/close on Linux.
        // Closing removes the window, which drops this ChatView and its
        // Client; the client's Drop closes the server's stdin pipe, so the
        // server exits. The wrapper carries the layout probe so the test can
        // assert the bar's bounds.
        let sidebar_toggle = div()
            .id("sidebar-toggle")
            .px_2()
            .py_1()
            .mx_1()
            .my_1()
            .cursor_pointer()
            .rounded(px(4.))
            .on_click({
                let weak = weak.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak.upgrade() {
                        view.update(cx, |view, cx| {
                            view.sidebar = !view.sidebar;
                            cx.notify();
                        });
                    }
                }
            })
            .text_sm()
            .child("☰");
        let title_bar = div()
            .flex_shrink_0()
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("title-bar".into(), bounds);
                }
            })
            .child(
                TitleBar::new()
                    // Piece 10 step 5: smoked glass `#040E14B3` over the
                    // wallpaper instead of the kit's mix gradient; the
                    // bottom hairline is `--nn-line` via the theme token.
                    .bg(theme::nn_title_bar())
                    .child(sidebar_toggle)
                    .child(
                        div()
                            .text_sm()
                            .text_color(tokens.colors.muted_foreground)
                            .child(folder.clone()),
                    ),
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

        let send_disabled = !self.send_enabled();
        let send_button = if self.active_running() {
            Button::new("send")
                .label("Stop")
                .danger()
        } else {
            Button::new("send")
                .label("Send")
                .primary()
        };
        let send_button = send_button.on_prepaint({
            let probe = probe.clone();
            move |bounds, _, _| {
                probe.borrow_mut().insert("send".into(), bounds);
            }
        });

        // Piece 10 step 6b: the folder and effort controls move into the
        // composer card's bottom row. The folder always shows the folder
        // name (also for the default folder) and keeps a down chevron and
        // a click while the session has no messages — the first prompt
        // records the folder server-side — and becomes a plain label
        // after; the effort dropdown rides every prompt, so a change
        // applies from the next message on.
        let folder_editable = self
            .active_chat()
            .is_some_and(|chat| chat.state.items.is_empty());
        let folder_path = self
            .active_chat()
            .and_then(|chat| chat.folder.clone())
            .unwrap_or_else(|| self.cwd.clone());
        let effort_value = self
            .active_chat()
            .map(|chat| chat.effort.clone())
            .unwrap_or_else(|| self.default_effort.clone());
        let folder_label: SharedString = folder_name(&folder_path).into();
        let text_probe = self.text_probe.clone();
        let label_probe = folder_label.clone();
        let folder_control: AnyElement = if folder_editable {
            let weak_pick = weak.clone();
            Button::new("folder-control")
                .label(folder_label.clone())
                .ghost()
                .xsmall()
                .dropdown_caret(true)
                .min_w_0()
                .on_prepaint({
                    let text_probe = text_probe.clone();
                    move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("folder-label".into(), label_probe.to_string());
                    }
                })
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Some(view) = weak_pick.upgrade() {
                        view.update(cx, |view, cx| view.pick_folder(cx));
                    }
                })
                .into_any_element()
        } else {
            div()
                .id("folder-control")
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_sm()
                .text_color(tokens.colors.muted_foreground)
                .on_prepaint({
                    let text_probe = text_probe.clone();
                    move |_, _, _| {
                        text_probe
                            .borrow_mut()
                            .insert("folder-label".into(), label_probe.to_string());
                    }
                })
                .child(folder_label.clone())
                .into_any_element()
        };
        let weak_effort = weak.clone();
        let effort_control = Button::new("effort-control")
            .label(effort_label(&effort_value))
            .ghost()
            .xsmall()
            .dropdown_caret(true)
            .flex_shrink_0()
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (label, value) in EFFORT_CHOICES {
                    let weak_item = weak_effort.clone();
                    let value = value.to_string();
                    let checked = value == effort_value;
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(checked)
                            .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                if let Some(view) = weak_item.upgrade() {
                                    view.update(cx, |view, cx| {
                                        view.set_effort(&value, cx);
                                    });
                                }
                            }),
                    );
                }
                menu
            });
        // Piece 10 step 6b: one composer card used in both states. The
        // card carries the skin's surfaces — `#081820E0` over the
        // wallpaper, a 10 px rounding, the `--nn-line` edge and the drop
        // shadow (`0 8px 30px #00000066`) — and the edge turns
        // `--nn-cyan` while the textarea has focus (the kit paints no
        // focus band of its own once the appearance is off). Two parts:
        // the textarea on top — the kit turns its own border, background
        // and focus ring off with `appearance(false)` — and a bottom row
        // with the folder and effort controls, a flexible spacer, and
        // Send/Stop.
        let composer_focused = self
            .textarea
            .read(cx)
            .presentation()
            .focus_handle()
            .is_focused(window);
        let composer_border = if composer_focused {
            theme::nn_cyan()
        } else {
            theme::nn_line()
        };
        // Design task step 5: the task list is the composer card's first
        // line. Collapsed by default it reads "TASK 2/4" + a segment bar +
        // the current task; a click expands the full list. The fold state is
        // kept per session. With no task list the line is absent and the
        // textarea is the first child.
        let task_section: Option<AnyElement> = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.todos.clone(),
                    chat.todo_folded,
                    chat.state.todos_stale,
                )
            })
            .and_then(|(todos, folded, stale)| {
                let todos = todos?;
                if todos.is_empty() {
                    return None;
                }
                let done = todos
                    .iter()
                    .filter(|t| t.status == TodoStatus::Completed)
                    .count();
                let total = todos.len();
                let current = todos
                    .iter()
                    .find(|t| t.status == TodoStatus::InProgress)
                    .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending))
                    .map(|t| t.content.clone());
                let mut section = div()
                    .id("todo-card")
                    .flex()
                    .flex_col()
                    .w_full()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("todo-card".into(), bounds);
                        }
                    });
                // The first line: TASK n/m, the progress bar and the current
                // task. A click folds or unfolds the full list; the chevron
                // is a fixed-width MONO box (Dosis has no ▸/▾ glyphs).
                let weak_fold = weak.clone();
                let task_line = div()
                    .id("todo-header")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .w_full()
                    .px_3()
                    .py_2()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::nn_row_hover()))
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_fold.upgrade() {
                            view.update(cx, |view, cx| {
                                if let Some(chat) = view.active_chat_mut() {
                                    chat.todo_folded = !chat.todo_folded;
                                }
                                cx.notify();
                            });
                        }
                    })
                    .child(theme::hud_label("TASK"))
                    .child(
                        div()
                            .font_family(theme::MONO)
                            .text_size(theme::TEXT_LABEL)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::nn_cyan())
                            .child(format!("{done}/{total}")),
                    )
                    .child(theme::segment_bar(done, total))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::TEXT_SMALL)
                            .text_color(theme::nn_dim_ink())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(current.unwrap_or_default()),
                    )
                    .child(marker_box(if folded { "▸" } else { "▾" }));
                section = section.child(task_line);
                if !folded {
                    for entry in &todos {
                        // The 2026-12-21 task: while the list is stale the
                        // in-progress item takes the neutral pending mark —
                        // a turn ended with the list unfinished, so nothing
                        // may look like it is running.
                        let shown = todo_shown_status(entry.status, stale);
                        let (marker_color, text_color) = match shown {
                            TodoStatus::Completed => (theme::nn_cyan(), theme::nn_dim_ink()),
                            TodoStatus::InProgress => (theme::nn_amber(), theme::nn_ink()),
                            TodoStatus::Pending => (theme::nn_dim_ink(), theme::nn_ink()),
                        };
                        section = section.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .px_3()
                                .text_size(theme::TEXT_SMALL)
                                .child(
                                    div()
                                        .w(px(14.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .font_family(theme::MONO)
                                        .text_color(marker_color)
                                        .child(shown.marker()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_color(text_color)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(entry.content.clone()),
                                ),
                        );
                    }
                }
                Some(section.into_any_element())
            });

        // Design task step 5: the context use lives on the composer's right
        // side — "CTX 47%" with an eight-block bar, amber from 80 %. With no
        // value the bar is empty and the number is a dash.
        let ctx_tokens = self.active_chat().and_then(|chat| chat.state.context_tokens);
        let ctx_percent = ctx_tokens.map(|t| {
            ((t as f64) * 100.0 / (CONTEXT_WINDOW as f64))
                .round()
                .clamp(0.0, 100.0) as usize
        });
        let ctx_color = if ctx_percent.unwrap_or(0) >= 80 {
            theme::nn_amber()
        } else {
            theme::nn_cyan()
        };
        let ctx_filled = ctx_percent.map(|p| (p * 8 + 50) / 100).unwrap_or(0);
        let ctx_block: AnyElement = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(theme::hud_label("CTX"))
            .child(
                div()
                    .font_family(theme::MONO)
                    .text_size(theme::TEXT_LABEL)
                    .text_color(ctx_color)
                    .child(match ctx_percent {
                        Some(p) => format!("{p}%"),
                        None => "—".to_string(),
                    }),
            )
            .child(theme::segment_bar_color(ctx_filled, 8, ctx_color))
            .into_any_element();

        let composer_card = div()
            .flex()
            .flex_col()
            .w_full()
            .relative()
            .bg(theme::nn_card())
            .border_1()
            .border_color(composer_border)
            .shadow(vec![BoxShadow::new(
                px(0.),
                px(8.),
                Hsla::from(rgb(0x000000)).alpha(0.4),
            )
            .blur_radius(px(30.))])
            .on_prepaint({
                let probe = probe.clone();
                move |bounds, _, _| {
                    probe.borrow_mut().insert("composer".into(), bounds);
                }
            })
            .when_some(task_section, |this, section| this.child(section))
            .child(
                Textarea::new(&self.textarea)
                    .appearance(false)
                    .px_3()
                    .pt_3(),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .pb_2()
                    .flex_wrap()
                    .child(folder_control)
                    .child(effort_control)
                    .child(div().flex_1())
                    .child(ctx_block)
                    .child(
                        send_button
                            .disabled(send_disabled)
                            .flex_shrink_0()
                            .on_click({
                                let weak = weak.clone();
                                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                                    let Some(view) = weak.upgrade() else {
                                        return;
                                    };
                                    view.update(cx, |view, cx| {
                                        if view.active_running() {
                                            view.stop(window, cx);
                                        } else {
                                            let text = view.textarea.read(cx).value().to_string();
                                            view.send(&text, window, cx);
                                        }
                                    });
                                }
                            }),
                    ),
            )
            // Design task step 5: square corners — the cyan HUD corners sit
            // over the 1 px border instead of a rounded radius.
            .child(theme::hud_corners());

        // Piece 10 step 7: the queue card sits above the composer. Messages
        // typed while the session runs wait here, in order. Every row is
        // drawn — the index given to send_now and drop_queued is the real
        // queue index — but the card is at most three rows high and the rest
        // scrolls inside it (the same overflow_y_scrollbar the sidebar rows
        // use). Each row carries the queued text, a ghost "Send now" that
        // jumps it to the front and an "x" that drops it. The card carries
        // the composer's surfaces so the two read as one stack.
        let queue_slot: AnyElement = {
            let queue: Vec<String> = self
                .active_chat()
                .map(|chat| chat.queue.clone())
                .unwrap_or_default();
            if queue.is_empty() {
                div().into_any_element()
            } else {
                let mut card = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(10.))
                    .bg(theme::nn_card())
                    .border_1()
                    .border_color(theme::nn_line())
                    .mb_2()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("queue".into(), bounds);
                        }
                    });
                // The rows live in a scroll region capped at three rows;
                // more than three and the overflow scrolls inside the card.
                let mut rows = div()
                    .max_h(QUEUE_ROW_H * 3.)
                    .overflow_y_scrollbar();
                for (index, text) in queue.into_iter().enumerate() {
                    let weak_send = weak.clone();
                    let weak_drop = weak.clone();
                    let text_probe = self.text_probe.clone();
                    let row_text = first_line_preview(&text, 80);
                    let row_text_probe = row_text.clone();
                    rows = rows.child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1()
                            .on_prepaint({
                                let probe = probe.clone();
                                let text_probe = text_probe.clone();
                                move |bounds, _, _| {
                                    probe.borrow_mut().insert(
                                        format!("queue-row-{index}"),
                                        bounds,
                                    );
                                    text_probe.borrow_mut().insert(
                                        format!("queue-row-{index}"),
                                        row_text_probe.clone(),
                                    );
                                }
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(tokens.colors.foreground)
                                    .child(row_text.clone()),
                            )
                            .child(
                                Button::new(format!("queue-send-now-{index}"))
                                    .label("Send now")
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = weak_send.upgrade() {
                                            view.update(cx, |view, cx| {
                                                view.send_now(index, cx)
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new(format!("queue-drop-{index}"))
                                    .label("x")
                                    .ghost()
                                    .xsmall()
                                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = weak_drop.upgrade() {
                                            view.update(cx, |view, cx| {
                                                view.drop_queued(index, cx)
                                            });
                                        }
                                    }),
                            ),
                    );
                }
                card = card.child(rows);
                card.into_any_element()
            }
        };

        // Piece 10 step 6b: the empty session shows one centred block —
        // the question line and the composer card 20 px below it — at
        // most 640 px wide, with 16 px margins when the column is
        // narrower; the session with messages shows the transcript and
        // puts the same card at the bottom, full width with the current
        // side margins. The same TextareaState backs both placements, so
        // the draft, the focus and the cursor survive the move.
        // Design task step 5: Juan's task list moved into the composer card —
        // its first line is built above as `task_section` ("TASK n/m", the
        // segment bar and the current task, collapsed by default). The
        // standalone card that used to sit above the composer is gone.

        let empty_session = self.active_items().is_empty();
        let (conversation, composer_bottom): (AnyElement, Option<AnyElement>) = if empty_session {
            (
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .px_4()
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("conversation".into(), bounds);
                        }
                    })
                    .child(
                        div()
                            .w_full()
                            .max_w(px(640.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_size(px(22.))
                                    .text_color(theme::nn_ink())
                                    .child("What do you want to do?"),
                            )
                            .child(queue_slot)
                            .child(div().mt(px(20.)).child(composer_card)),
                    )
                    .into_any_element(),
                None,
            )
        } else {
            (
                div()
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
                    .child(conversation_scroller)
                    .into_any_element(),
                Some({
                    // Design task step 5: the task list lives in the composer
                    // card's first line, so the bottom stack is the queue and
                    // the composer card only. The queue keeps working above the
                    // composer, as do the warnings.
                    div()
                        .flex_shrink_0()
                        .w_full()
                        .px_4()
                        .pt_1()
                        .pb_2()
                        .child(queue_slot)
                        .child(composer_card)
                        .into_any_element()
                }),
            )
        };

        // The footer follows the session on screen (piece 10 step 4b): its
        // status, its elapsed seconds. A background session's status updates
        // its row's dot only. Piece 10 step 6b: the folder leaves the
        // footer — the title bar and the composer card already show it. A
        // session with messages shows status and model; an empty session
        // hides the footer while the status is idle and shows only the
        // status text while connecting, stopped or in error.
        let status_text = if !self.initialized
            && self
                .active_chat()
                .is_none_or(|chat| chat.state.error.is_none())
        {
            "connecting…".to_string()
        } else if self
            .active_chat()
            .is_some_and(|chat| chat.state.error.is_some())
        {
            "server stopped".to_string()
        } else if self
            .active_chat()
            .is_some_and(|chat| chat.state.waiting_for_approval())
        {
            "waiting for your approval".to_string()
        } else {
            self.active_chat()
                .map(|chat| match chat.state.status {
                    Status::Compacting => "compacting".to_string(),
                    Status::Running => "running".to_string(),
                    Status::Idle => "idle".to_string(),
                })
                .unwrap_or_else(|| "idle".to_string())
        };
        let elapsed_s = if self.active_running() {
            self.active_started().map(|t| t.elapsed().as_secs())
        } else {
            None
        };
        let footer_idle_and_empty = empty_session
            && self.initialized
            && self
                .active_chat()
                .is_none_or(|chat| {
                    chat.state.error.is_none()
                        && !chat.state.waiting_for_approval()
                        && matches!(chat.state.status, Status::Idle)
                });
        // Piece 10 step 7: the footer is built as parts — status and elapsed
        // seconds, the step count (only while the turn runs), the context
        // window use (in thousands, amber from 80 %), the cache share, the
        // token rate and the model — joined by `·`. A part with no value is
        // left out. The pure builder lives in state.rs; the whole line lands
        // in the text probe so the layout tests can read it. One line always:
        // nowrap and clipped at the right edge.
        let (step, context_tokens, cache_percent, tok_per_s, avg_tok_per_s) = self
            .active_chat()
            .map(|chat| {
                (
                    chat.state.step,
                    chat.state.context_tokens,
                    chat.state.cache_percent,
                    chat.state.tok_per_s,
                    chat.state.avg_tok_per_s(),
                )
            })
            .unwrap_or((0, None, None, None, None));
        // Piece: background commands — the active session's jobs still
        // running, for the footer's "N job running" part.
        let running_jobs = self
            .active_chat()
            .map(|chat| chat.state.running_jobs)
            .unwrap_or(0);
        let footer_parts = if empty_session {
            Vec::new()
        } else {
            state::footer_parts(
                &status_text,
                elapsed_s,
                self.active_running(),
                step,
                context_tokens,
                cache_percent,
                tok_per_s,
                avg_tok_per_s,
                CONTEXT_WINDOW,
                MODEL,
                running_jobs,
            )
        };
        let footer = if footer_idle_and_empty {
            None
        } else {
            let line = if empty_session {
                status_text.clone()
            } else {
                state::footer_text(
                    &status_text,
                    elapsed_s,
                    self.active_running(),
                    step,
                    context_tokens,
                    cache_percent,
                    tok_per_s,
                    avg_tok_per_s,
                    CONTEXT_WINDOW,
                    MODEL,
                    running_jobs,
                )
            };
            text_probe.borrow_mut().insert("footer".into(), line);
            let mut footer = div().flex().flex_row()
                .w_full()
                .px_4()
                .pb_2()
                .gap_2()
                .flex_shrink_0()
                .text_sm()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_color(tokens.colors.muted_foreground)
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("footer".into(), bounds);
                    }
                });
            if empty_session {
                footer = footer.child(status_text);
            } else {
                let mut first = true;
                for part in footer_parts {
                    if !first {
                        footer = footer.child("·");
                    }
                    first = false;
                    footer = footer.child(if part.amber {
                        div().text_color(theme::nn_amber()).child(part.text)
                    } else {
                        div().child(part.text)
                    });
                }
            }
            Some(footer)
        };

        // The sidebar (design task step 4, sidebar task step 2): a column
        // with the new-session button and the session rows, grouped under hud
        // labels by the local date of the last update. The rows container
        // scrolls on its own; the layout test guards it inside the window.
        // Three row kinds (sidebar task step 2): a task row (change reports,
        // 2 minutes or more of worked time, running or waiting) shows the
        // engine's label under a status mark, over a muted folder · worked ·
        // ±lines line with the clock time at the right edge; a running row
        // adds "RUNNING n/m · elapsed" and the current task item; everything
        // else is a quick chat — one muted line with the label and the clock
        // time. Hovering any row shows a tooltip with the full label, path,
        // turns and files changed; the active row keeps its teal background
        // and gains a 3 px cyan left bar.
        let sidebar = self.sidebar.then(|| {
            // Design task step 4: group the rows by the local date of the
            // last update. The server sends them newest-first, so a group's
            // header is emitted the first time its group shows up.
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let tz_offset = local_utc_offset_secs();
            let today = local_day_number(now_ms, tz_offset);
            let mut rows: Vec<AnyElement> = Vec::new();
            let mut last_group: Option<SidebarGroup> = None;
            for row in self.rows.iter() {
                let group = sidebar_group(local_day_number(row.updated, tz_offset), today);
                if last_group != Some(group) {
                    rows.push(group_header(group));
                    last_group = Some(group);
                }
                let active = self.active.as_deref() == Some(row.id.as_str());
                // Sidebar task step 2: the row's clock time, folder and kind.
                let clock = clock_label(row.updated, tz_offset, today);
                let folder = folder_display(&row.cwd);
                let is_task = row.files_changed.is_some()
                    || row.worked_ms >= TASK_ROW_MIN_WORKED_MS
                    || row.running
                    || row.waiting_approval;
                // Sidebar task step 2: the live data a running row reads —
                // the task list (done/total and the current item) and the
                // turn's elapsed time — from the session this view knows.
                let live = if row.running {
                    self.sessions.get(&row.id).map(|chat| {
                        let todos = chat.state.todos.clone().unwrap_or_default();
                        let done = todos
                            .iter()
                            .filter(|t| t.status == TodoStatus::Completed)
                            .count();
                        let current = todos
                            .iter()
                            .find(|t| t.status == TodoStatus::InProgress)
                            .or_else(|| todos.iter().find(|t| t.status == TodoStatus::Pending))
                            .map(|t| t.content.clone());
                        let elapsed = elapsed_label(chat.started);
                        RunningLive {
                            has_todos: !todos.is_empty(),
                            done,
                            total: todos.len(),
                            current,
                            elapsed,
                        }
                    })
                } else {
                    None
                };
                let weak_row = weak.clone();
                let session_id = row.id.clone();
                // Piece 10 step 5: the skin's row states — active
                // `#22E4F224`, hover `#22E4F214` (skin.css).
                let row_bg = if active {
                    theme::nn_row_active()
                } else {
                    Hsla::transparent_black()
                };
                // Sidebar task step 2: the hover tooltip — full label, full
                // path, turn count and change reports.
                let tooltip_data = RowTooltip {
                    label: row.label.clone(),
                    path: row.cwd.clone(),
                    turns: row.turns,
                    files_changed: row.files_changed,
                    added: row.added,
                    removed: row.removed,
                };
                let mut row_el = div()
                    .id(format!("session-row-{}", row.id))
                    .relative()
                    .flex()
                    .flex_col()
                    .px_3()
                    .cursor_pointer()
                    .bg(row_bg)
                    .tooltip(move |_: &mut Window, cx: &mut App| {
                        let data = tooltip_data.clone();
                        cx.new(|_| data).into()
                    });
                if row.running || is_task {
                    row_el = row_el.py_2();
                } else {
                    // Sidebar task step 2: quick chats get less vertical
                    // padding than task and running rows.
                    row_el = row_el.py_1();
                }
                row_el = row_el
                    .when(!active, |this| {
                        this.hover(|style| style.bg(theme::nn_row_hover()))
                    })
                    .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        if let Some(view) = weak_row.upgrade() {
                            view.update(cx, |v, cx| v.open_session(&session_id, cx));
                        }
                    });
                // Sidebar task step 2: the row's content by kind.
                if row.running {
                    row_el = row_el.children(running_row_children(row, live.as_ref(), &clock, active));
                } else if is_task {
                    row_el = row_el.children(task_row_children(row, &clock, &folder, active));
                } else {
                    row_el = row_el.children(quick_row_children(row, &clock));
                }
                // Design task step 4: the active row gains a 3 px cyan
                // bar down its left edge.
                row_el = row_el.when(active, |this| {
                    this.child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(px(3.))
                            .bg(theme::nn_cyan()),
                    )
                });
                rows.push(row_el.into_any_element());
            }
            // Piece 10 step 5: the frosted sidebar of skin.css — the
            // pre-blurred wallpaper under a `#040E14C7` wash, and the neon
            // edge where the skin draws a cyan→magenta border-image. The
            // photo is loaded from the theme dir; a missing file falls back
            // to the wash alone (the layout test covers that).
            let sidebar_photo = self.theme_dir.join("wallpaper-blur.jpg");
            div()
                // Sidebar task step 3: the width Juan drags (240..=480,
                // default 300), resolved from the saved preference.
                .w(px(sidebar_width))
                .flex()
                .flex_col()
                .min_h_0()
                .flex_shrink_0()
                // The window-sized photo inside is clipped to the sidebar
                // (Juan 2026-12-19); GPUI clips rectangularly, so the wash
                // and the edge keep their own corners.
                .overflow_hidden()
                .on_prepaint({
                    let probe = probe.clone();
                    move |bounds, _, _| {
                        probe.borrow_mut().insert("sidebar".into(), bounds);
                    }
                })
                // The frosted layer: behind the content, full size. The
                // photo and the wash are both absolute, so the wash covers
                // the photo instead of being laid out below it and clipped
                // away at the window edge (Juan 2026-12-19). The photo is
                // window-sized and pulled up by the title bar height, so
                // the blurred picture lines up with the wallpaper behind
                // the chat; the sidebar's overflow-hidden clips it (and it
                // follows window resizes, read from `window.bounds()` every
                // frame). GPUI has no object-position, so the crop is
                // centred instead of the skin's `center 55%` (RESULTS.md,
                // piece 10 step 5).
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(
                            div()
                                .absolute()
                                .top(TITLE_BAR_HEIGHT * -1.)
                                .left_0()
                                .w(window.bounds().size.width)
                                .h(window.bounds().size.height)
                                .child(
                                    img(sidebar_photo)
                                        .size_full()
                                        .object_fit(ObjectFit::Cover)
                                        .with_fallback(|| div().into_any_element()),
                                )
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("photo".into(), bounds);
                                    }
                                }),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .bg(theme::nn_sidebar_overlay())
                                .on_prepaint({
                                    let probe = probe.clone();
                                    move |bounds, _, _| {
                                        probe.borrow_mut().insert("wash".into(), bounds);
                                    }
                                }),
                        ),
                )
                // The neon edge: GPUI gradients take two stops, so the
                // skin's cyan→magenta→amber fade keeps the first two.
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(px(1.))
                        .bg(linear_gradient(
                            180.,
                            linear_color_stop(theme::nn_cyan(), 0.),
                            linear_color_stop(theme::nn_magenta(), 1.),
                        )),
                )
                // Brand mark: the skin's 96 px sidebar header holds the
                // logo at its 216x65 aspect.
                .child(
                    div()
                        .h(px(96.))
                        .flex()
                        .items_center()
                        .px_3()
                        .child(
                            img("brand.svg")
                                .w(px(216.))
                                .h(px(65.))
                                .object_fit(ObjectFit::Contain)
                                .with_fallback(|| div().into_any_element()),
                        ),
                )
                // New session: the skin's magenta tube — `#FF2E8812` fill,
                // `#FF2E8899` edge, `#FFD6E8` text, `0 0 10px #FF2E8833`
                // glow. GPUI cannot vary a glow on hover, so the hover keeps
                // the fill and only the edge goes full magenta (the skin
                // keeps the fill there too).
                .child(
                    // Design task step 1: the New session button's label is
                    // 700 (Dosis Bold). The kit Button sets no font_weight of
                    // its own, so the label inherits it from this wrapper.
                    div()
                        .p_2()
                        .font_weight(FontWeight::BOLD)
                        .child(
                            Button::new("new-session")
                                .label("New session")
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(theme::nn_magenta())
                                        .foreground(theme::nn_new_session_text())
                                        .hover(theme::nn_new_session_bg())
                                        .active(theme::nn_new_session_bg()),
                                )
                                .bg(theme::nn_new_session_bg())
                                .border_1()
                                .border_color(theme::nn_new_session_border())
                                .text_color(theme::nn_new_session_text())
                                .shadow(vec![BoxShadow::new(
                                    px(0.),
                                    px(0.),
                                    theme::nn_new_session_glow(),
                                )
                                .blur_radius(px(10.))])
                                .on_click({
                                    let weak = weak.clone();
                                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                        if let Some(view) = weak.upgrade() {
                                            view.update(cx, |view, cx| {
                                                view.new_session(cx)
                                            });
                                        }
                                    }
                                }),
                        ),
                )
                // The probed flex item wraps the scrollable: the probe then
                // measures the sidebar's row region (the layout the test
                // checks), not the scroll content inside it.
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .on_prepaint({
                            let probe = probe.clone();
                            move |bounds, _, _| {
                                probe.borrow_mut().insert("session-rows".into(), bounds);
                            }
                        })
                        .child(
                            div()
                                .size_full()
                                .overflow_y_scrollbar()
                                .children(rows),
                        ),
                )
                // Sidebar task step 3: the drag handle on the right edge,
                // above everything (last child, so topmost): 240..=480 px,
                // double click restores the default 300.
                .child(self.width_handle(WidthHandle::Sidebar, &weak))
                .into_any_element()
        });

        // The chat column: transcript, then the optional notice and error
        // banner, then the composer card (session with messages) and the
        // footer. min_w_0 lets it shrink beside the sidebar without pushing
        // the card outside the window.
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
        // Design task step 3: the reading panel — full height, #050E14 at
        // ~90%, the dragged text width plus a 24 px gutter each side
        // (sidebar task step 3), centred; it fills the chat area when the
        // window is too narrow. The empty session keeps today's look, so it
        // gets no panel.
        if !empty_session {
            chat_column = chat_column.child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .mx_auto()
                    .w_full()
                    .max_w(px(reading_panel_width))
                    .bg(theme::nn_bg().alpha(0.9))
                    .on_prepaint({
                        let probe = probe.clone();
                        move |bounds, _, _| {
                            probe.borrow_mut().insert("chat-panel".into(), bounds);
                        }
                    }),
            );
        }
        let mut chat_column = chat_column.child(conversation);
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
        if let Some(bottom) = composer_bottom {
            // Design task step 3: the task list and the composer share the
            // same centred reading column as the transcript — the dragged
            // width (sidebar task step 3), not a constant — so the bottom
            // stack sits in the same column (and the same panel).
            chat_column = chat_column.child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(reading_width))
                            .child(bottom),
                    ),
            );
        }
        if let Some(footer) = footer {
            // Sidebar task step 4: the footer line joins the reading column —
            // the same centred max-width column as the transcript rows and the
            // composer — so its text starts at the column's left edge (the
            // rows' and the composer's px_4 inset) instead of the chat area's
            // left edge. Juan 2026-12-22: the footer drifted left of the
            // reading column once the column became draggable.
            chat_column = chat_column.child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w_full()
                            .max_w(px(reading_width))
                            .child(footer),
                    ),
            );
        }
        // Sidebar task step 3: the reading column's two drag handles, on a
        // layer added last, so topmost: a plain wrapper the same width as
        // the panel (text width plus the 48 px gutter) with the two ~10 px
        // strips on its edges. The wrapper itself carries no listeners, so
        // it has no hitbox and mouse events pass through it to the
        // transcript; only the strips claim the pointer. Double click on a
        // strip restores the default 760.
        if !empty_session {
            chat_column = chat_column.child(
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
            .on_action(cx.listener(Self::on_stop))
            .on_action(cx.listener(Self::on_input_escape))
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
                    .bg(theme::nn_veil()),
            )
            .child(title_bar)
            .child(body)
    }
}

impl ChatView {
    fn render_item(
        &self,
        index: usize,
        weak: &WeakEntity<ChatView>,
        cx: &App,
    ) -> impl IntoElement {
        // Piece 10 step 4b: rows render the session on screen; the other
        // sessions' transcripts live in their own SessionChat and are only
        // drawn when their row is opened.
        let Some(chat) = self.active_chat() else {
            return div();
        };
        let Some(item) = chat.state.items.get(index) else {
            return div();
        };
        let tokens = cx.theme().semantic_tokens();
        match item.kind {
            // User message: a bubble that fits its text up to 620 px and sits
            // right-aligned (Juan 2026-12-18). The outer row is a flex
            // container so `justify_end` right-aligns the shrink-to-fit bubble.
            ItemKind::User => div()
                .w_full()
                .px_4()
                .flex()
                .justify_end()
                .child(
                    // Piece 10 step 5: the skin's user bubble — the card
                    // `#081820E0` with a `--nn-line` edge, a 3 px magenta
                    // left bar and the `-4px 0 14px #FF2E8822` glow. GPUI
                    // has no per-side border colour, so the bar is a child
                    // strip with the bubble's rounded left corners.
                    // Design task step 3: the bubble keeps its card, magenta
                    // bar and glow, but is capped at 85% of the reading column
                    // (a fraction, so it scales when the window is narrow).
                    div()
                        .max_w(relative(0.85))
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(theme::nn_line())
                        .bg(theme::nn_card())
                        .shadow(vec![BoxShadow::new(
                            px(-4.),
                            px(0.),
                            theme::nn_bubble_glow(),
                        )
                        .blur_radius(px(14.))])
                        .child(
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(3.))
                                .rounded_tl(px(8.))
                                .rounded_bl(px(8.))
                                .bg(theme::nn_magenta()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme::nn_ink())
                                .child(item.text.clone()),
                        ),
                ),
            // Reasoning row: left-aligned with the same left edge, size and
            // muted colour as the tool rows (Juan 2026-12-18); a plain div,
            // not a centred button. Clicking toggles the collapsed preview.
            ItemKind::Reasoning => {
                let preview = first_line_preview(&item.text, 90);
                let marker = if item.open { "▾" } else { "▸" };
                let row = div()
                    .id(format!("reasoning-{index}"))
                    // Layout probe (layout_test): the row's painted bounds,
                    // so the test can measure row heights and the gaps
                    // between consecutive rows. Zero-cost in normal use.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .w_full()
                    .px_4()
                    .text_sm()
                    // Design task step 3: reasoning rows are the most muted
                    // tone in the transcript.
                    .text_color(theme::nn_dim_ink().alpha(0.65))
                    .cursor_pointer()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.toggle_reasoning(index, cx);
                                });
                            }
                        }
                    })
                    // Design task step 3: the ▸/▾ marker is a fixed-width
                    // MONO box (Dosis lacks it); the preview is one line, cut
                    // with an ellipsis.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .mr(theme::SP_XS)
                                    .child(marker_box(marker)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(format!("reasoning · {preview}")),
                            ),
                    );
                if item.open {
                    div()
                        .child(row)
                        .child(
                            div()
                                .px_6()
                                .pb_2()
                                .text_sm()
                                .text_color(theme::nn_dim_ink().alpha(0.65))
                                .child(item.text.clone()),
                        )
                } else {
                    div().child(row)
                }
            }
            ItemKind::AssistantText => div()
                .w_full()
                .px_4()
                .child(
                    chat.text_states
                        .get(&index)
                        // Design task step 1: the MONO/13 px code style and a
                        // 1.55 line height for the assistant prose. gpui's
                        // line height is a rem/px length, not a pure font
                        // multiplier, so 1.55 is expressed in rems.
                        .map(|ts| {
                            TextView::new(ts)
                                .selectable(true)
                                .stream_fade(true)
                                .style(text_view_style())
                                // Design task step 3: bullet/number markers get
                                // the dim ink through the kit's list_style (a
                                // kit refinement, not a patch), so lists read
                                // as one calm surface.
                                .list_style(
                                    StyleRefinement::default()
                                        .text_color(theme::nn_dim_ink()),
                                )
                                .line_height(rems(1.55))
                                .into_any_element()
                        })
                        .unwrap_or_else(|| div().into_any_element()),
                ),
            ItemKind::ToolCall => {
                let Some(tool) = &item.tool else {
                    return div();
                };
                let (mut marker, mut failed) = match tool.status {
                    state::ToolStatus::Running => ("⋯", false),
                    // A ran bash call is never an error in dsh, but a
                    // non-zero exit or a killed command still reads as a
                    // failure: the trailing marker in the result text (the
                    // `result_note`) turns the tick into a cross.
                    state::ToolStatus::Ok if tool.result_note.is_some() => ("✗", true),
                    state::ToolStatus::Ok => ("✓", false),
                    state::ToolStatus::Error => ("✗", true),
                };
                let mut note = tool.result_note.clone();
                // Piece: background commands — a background job row with a job
                // is driven by the job's state: ⋯ "running" while it runs, and
                // ✓/✗ with its exit code when it ends. Rows without a job (the
                // cap refusal, a spawn failure) and every other row keep the
                // result-driven marker and note above.
                if tool.background {
                    if let Some(job) = &tool.job {
                        marker = job.marker();
                        failed = !(job.running || job.ok);
                        note = Some(job.text());
                    }
                }
                // Design task step 3: the tick is cyan while the call is ok or
                // running and stays red when it failed (red = failed). The
                // tool name reads in the dim ink and its argument in a more
                // muted tone; the row is one line, cut with an ellipsis.
                let tick_color = if failed {
                    tokens.colors.destructive_foreground
                } else {
                    theme::nn_cyan()
                };
                let mut argument = String::new();
                if !tool.args.is_empty() {
                    argument.push_str(&tool.args);
                }
                if let Some(note) = &note {
                    if !argument.is_empty() {
                        argument.push(' ');
                    }
                    argument.push_str(&format!("— {note}"));
                }
                div()
                    .w_full()
                    .px_4()
                    .text_sm()
                    // Layout probe (layout_test): see the reasoning row.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .text_color(tick_color)
                                    .mr(theme::SP_XS)
                                    .child(marker_box(marker)),
                            )
                            .child(
                                div()
                                    .text_color(theme::nn_dim_ink())
                                    .flex_shrink_0()
                                    .child(format!("{} ", tool.name)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(theme::nn_dim_ink().alpha(0.8))
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(argument),
                            ),
                    )
            }
            ItemKind::Notice => div()
                .w_full()
                .px_4()
                .text_sm()
                .text_color(tokens.colors.muted_foreground)
                .child(item.text.clone()),
            // Approval card (piece 10 step 3): sits where the guarded tool
            // call is about to appear, shows the full command escaped and
            // scrollable (never truncated), the folder, plain access words,
            // the model's own justification and the judge rule that
            // deferred it, plus the two buttons. Once answered or cancelled
            // it collapses to one muted line.
            ItemKind::Approval => {
                let Some(info) = item.approval.clone() else {
                    return div();
                };
                if info.status != ApprovalStatus::Pending {
                    let verdict = match info.status {
                        ApprovalStatus::Allowed => "allowed",
                        ApprovalStatus::Denied => "denied",
                        _ => "cancelled",
                    };
                    return div()
                        .w_full()
                        .px_4()
                        .text_sm()
                        .text_color(tokens.colors.muted_foreground)
                        .child(format!("Approval {verdict} · {}", info.tool));
                }
                let deny_button = Button::new(format!("approval-deny-{index}"))
                    .label("Deny")
                    .secondary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, false, window, cx);
                                });
                            }
                        }
                    });
                let allow_button = Button::new(format!("approval-allow-{index}"))
                    .label("Allow once")
                    .primary()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |view, cx| {
                                    view.answer_approval(index, true, window, cx);
                                });
                            }
                        }
                    });
                div()
                    .w_full()
                    .px_4()
                    .py_1()
                    .child(
                        div()
                            .max_w(px(620.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_3()
                            .py_3()
                            // Piece 10 step 5: the skin has no approval
                            // surface, so the card takes the theme's
                            // language — opaque `#0A1C24` (the translucent
                            // card would need a live blur), the amber neon
                            // as its edge and a soft amber glow. Design task
                            // step 5: square corners with amber HUD corners
                            // over the 1 px border.
                            .relative()
                            .border_1()
                            .border_color(theme::nn_amber())
                            .bg(theme::nn_card_solid())
                            .shadow(vec![BoxShadow::new(
                                px(0.),
                                px(0.),
                                theme::nn_amber().alpha(0.15),
                            )
                            .blur_radius(px(12.))])
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::nn_amber())
                                    .child(format!("Approval needed · {}", info.tool)),
                            )
                            .child(
                                // The full command, escaped on the way in:
                                // no control character can move the cursor
                                // or hide text, and nothing is truncated —
                                // the block scrolls instead. The outer div
                                // carries the cap and the layout probe; the
                                // Scrollable keeps the caller's maximum size
                                // as its viewport and scrolls the content
                                // inside it (the kit strips the max from the
                                // content so the block can overflow).
                                div()
                                    .max_h(px(240.))
                                    .on_prepaint({
                                        let probe = self.bounds_probe.clone();
                                        move |bounds, _, _| {
                                            probe
                                                .borrow_mut()
                                                .insert("approval-target".into(), bounds);
                                        }
                                    })
                                    .child(
                                        div()
                                            .max_h(px(240.))
                                            .font_family(theme::MONO)
                                            .text_sm()
                                            .overflow_y_scrollbar()
                                            .child(info.target.clone()),
                                    ),
                            )
                            // What will be done, from the call's arguments
                            // (piece 10 step 3): edit's old/new text,
                            // write's content. Already escaped and capped
                            // at eight lines on the way in (state.rs), so
                            // no block scrolls.
                            .children(info.details.iter().map(|detail| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(tokens.colors.muted_foreground)
                                            .child(format!("{}:", detail.label)),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::MONO)
                                            .text_sm()
                                            .child(detail.text.clone()),
                                    )
                            }))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Session folder: {}", info.folder)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!("Access: {}", info.access)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .child(format!("The model says: {}", info.justification)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(tokens.colors.muted_foreground)
                                    .child(format!(
                                        "Why you are asked: {}",
                                        defer_sentence(&info.rule).unwrap_or(&info.rule)
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .pt_1()
                                    .child(deny_button)
                                    .child(allow_button)
                            )
                            // Design task step 5: amber HUD corners in the
                            // top-left and bottom-right of the approval card.
                            .child(theme::hud_corners_color(theme::nn_amber())),
                    )
            }
            // Piece 11: the end-of-turn file-changes card. Folded by default
            // to one header line — "N files changed  +A -R" — that unfolds on
            // click to a row per file; clicking a file unfolds its diff, one
            // file at a time, so a large diff never slows the scroll. Added
            // lines are green, removed red, context neutral, all monospace,
            // in the theme's diff palette (theme.rs guards the contrast).
            ItemKind::FileChanges => {
                let Some(changes) = item.changes.clone() else {
                    return div();
                };
                let n = changes.files.len();
                let marker = if item.open { "▾" } else { "▸" };
                // The header: marker + count, then the coloured totals.
                let header = div()
                    .id(format!("changes-{index}"))
                    // Layout probe (layout_test): the row's painted bounds.
                    .on_prepaint({
                        let probe = self.bounds_probe.clone();
                        move |bounds, _, _| {
                            probe
                                .borrow_mut()
                                .insert(format!("row-{index}"), bounds);
                        }
                    })
                    .w_full()
                    .px_4()
                    .py_1()
                    .text_sm()
                    .text_color(tokens.colors.muted_foreground)
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .on_click({
                        let weak = weak.clone();
                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                            if let Some(view) = weak.upgrade() {
                                view.update(cx, |v, cx| {
                                    v.toggle_changes_card(index, cx);
                                });
                            }
                        }
                    })
                    // The ▸/▾ marker is a fixed-width MONO box (Dosis lacks
                    // it), grouped tight against the count.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .child(marker_box(marker))
                            .child(format!("{n} files changed")),
                    )
                    .child(
                        div()
                            .text_color(theme::nn_diff_add_fg())
                            .child(format!("+{}", changes.added)),
                    )
                    .child(
                        div()
                            .text_color(theme::nn_diff_del_fg())
                            .child(format!("-{}", changes.removed)),
                    );
                if !item.open {
                    return div().child(header);
                }
                // Unfolded: the file rows, then the one open file's diff.
                let open_file = chat.open_diff_file.get(&index).copied();
                let mut card = div()
                    .w_full()
                    // Design task step 5: the unfolded file-changes card is a
                    // HUD card — square corners, 1 px line border, the card
                    // surface, and cyan corners (added as its last child).
                    .relative()
                    .border_1()
                    .border_color(theme::nn_line())
                    .bg(theme::nn_card())
                    .px_4()
                    .pb_1()
                    .child(header)
                    .child(
                        div()
                            .px_6()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(changes.files.iter().enumerate().map(|(file_index, file)| {
                                let status_color = match file.status {
                                    state::FileChangeStatus::Added => theme::nn_diff_add_fg(),
                                    state::FileChangeStatus::Deleted => theme::nn_diff_del_fg(),
                                    state::FileChangeStatus::Modified => theme::nn_amber(),
                                    state::FileChangeStatus::Renamed => theme::nn_cyan(),
                                };
                                let path = match &file.old_path {
                                    Some(old) if old != &file.path => {
                                        format!("{old} → {}", file.path)
                                    }
                                    _ => file.path.clone(),
                                };
                                let row = div()
                                    .id(format!("changes-file-{index}-{file_index}"))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .text_sm()
                                    .cursor_pointer()
                                    .on_click({
                                        let weak = weak.clone();
                                        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                                            if let Some(view) = weak.upgrade() {
                                                view.update(cx, |v, cx| {
                                                    v.toggle_diff_file(index, file_index, cx);
                                                });
                                            }
                                        }
                                    })
                                    .child(
                                        div()
                                            .text_color(status_color)
                                            .child(file.status.marker().to_string()),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::MONO)
                                            .text_color(theme::nn_ink())
                                            .child(path),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .text_color(theme::nn_diff_add_fg())
                                                    .child(format!("+{}", file.added)),
                                            )
                                            .child(
                                                div()
                                                    .text_color(theme::nn_diff_del_fg())
                                                    .child(format!("-{}", file.removed)),
                                            ),
                                    );
                                // The open file's diff sits under its row.
                                if open_file == Some(file_index) {
                                    div()
                                        .flex()
                                        .flex_col()
                                        .child(row)
                                        .child(diff_block(file))
                                        .into_any_element()
                                } else {
                                    row.into_any_element()
                                }
                            })),
                    );
                // The cut marks: the server caps the file list and the total
                // size; say so plainly when a cap bit.
                if changes.files_cut || changes.total_cut {
                    let mut note = String::new();
                    if changes.files_cut {
                        note.push_str("the file list is cut — showing the first ");
                        note.push_str(&n.to_string());
                    }
                    if changes.total_cut {
                        if !note.is_empty() {
                            note.push_str("; ");
                        }
                        note.push_str("some diffs are cut for size");
                    }
                    card = card.child(
                        div()
                            .px_6()
                            .pt_1()
                            .text_sm()
                            .text_color(tokens.colors.muted_foreground)
                            .child(format!("… {note}")),
                    );
                }
                // Design task step 5: the cyan HUD corners close the card.
                card = card.child(theme::hud_corners());
                div().child(card)
            }
        }
    }
}

/// Row spacing, defined once (Juan 2026-12-18): 4 px between consecutive
/// tool/reasoning rows; 12 px around text blocks (assistant markdown) and
/// user messages. Returns the top margin for the item at `index`; the first
/// row sits flush against the top of the scroller.
fn row_gap(items: &[Item], index: usize) -> Pixels {
    if index == 0 || index >= items.len() {
        return px(0.);
    }
    let prev = items[index - 1].kind;
    let cur = items[index].kind;
    // Design task step 3: 24 px before a user message, 16 px around
    // assistant text, 4 px between tool and reasoning rows.
    if matches!(cur, ItemKind::User) {
        return theme::SP_XL;
    }
    if matches!(cur, ItemKind::AssistantText) || matches!(prev, ItemKind::AssistantText) {
        return theme::SP_LG;
    }
    theme::SP_XS
}

/// The session folder's basename, used as the window title and the title-bar
/// label. Falls back to "." for an empty or root-like path.
fn folder_name(cwd: &str) -> String {
    std::path::Path::new(cwd)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".into())
}

/// First non-empty line of `text`, truncated for the collapsed row.
fn first_line_preview(text: &str, max_chars: usize) -> String {
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = line.trim().chars().take(max_chars).collect();
    if line.trim().chars().count() > max_chars {
        out.push('…');
    }
    out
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

/// The assistant text view's style (design task step 1): fenced code renders
/// in JetBrains Mono at 13 px. Every other `TextViewStyle` field is left at
/// its default — the kit folds them onto the active theme, so an untouched
/// field keeps its themed value. STEP 3 extends this with the paragraph gap
/// and the list markers.
fn text_view_style() -> TextViewStyle {
    TextViewStyle::default()
        // Design task step 3: the paragraph gap is set through the kit's
        // TextViewStyle (never by patching the kit), a touch tighter than the
        // 0.75 rem default for a cleaner reading column.
        .paragraph_gap(rems(0.5))
        .code_block(
            StyleRefinement::default()
                .font_family(theme::MONO)
                .text_size(px(13.)),
        )
        // Juan 2026-12-22: markdown tables rendered on the near-black theme
        // surface. The table frame sits on the card colour and the header row
        // is one step lighter, both through the kit's TextViewStyle refinements
        // (never by patching the kit). The container background is painted from
        // `table_background().unwrap_or(surface)` then refined by `style.table()`,
        // so the refinement's background wins; the header row takes
        // `style.table_head()`'s background over the themed one.
        .table(StyleRefinement::default().bg(theme::nn_card_solid()))
        .table_head(StyleRefinement::default().bg(theme::nn_table_head()))
}

/// Piece 11: one file's diff as coloured monospace lines. A line starting
/// `+` is added (green on its tint), `-` removed (red on its tint), anything
/// else — context, hunk headers, file headers — neutral. A binary file has no
/// diff to show. The server caps each diff at 400 lines, so the block is
/// bounded and only the one open file's diff is ever rendered.
fn diff_block(file: &state::FileChange) -> impl IntoElement {
    if file.binary {
        return div()
            .px_2()
            .text_sm()
            .text_color(theme::nn_dim_ink())
            .child("(binary file — no diff)");
    }
    if file.diff.trim().is_empty() {
        return div();
    }
    div()
        .px_2()
        .py_1()
        .font_family(theme::MONO)
        .text_sm()
        .flex()
        .flex_col()
        .children(file.diff.lines().map(|line| {
            let (fg, bg) = if line.starts_with('+') {
                (theme::nn_diff_add_fg(), theme::nn_diff_add_bg())
            } else if line.starts_with('-') {
                (theme::nn_diff_del_fg(), theme::nn_diff_del_bg())
            } else {
                (theme::nn_dim_ink(), theme::nn_card_solid())
            };
            div()
                .w_full()
                .px_2()
                .text_color(fg)
                .bg(bg)
                .child(line.to_string())
                .into_any_element()
        }))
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

/// The short month names for the row's clock label (sidebar task step 2).
const MONTHS_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The live data a running sidebar row reads (sidebar task step 2): the task
/// list's progress and current item, and the turn's elapsed time.
struct RunningLive {
    has_todos: bool,
    done: usize,
    total: usize,
    current: Option<String>,
    elapsed: Option<String>,
}

/// The hover tooltip of a sidebar row (sidebar task step 2): the full label,
/// the full path, the turn count and the change reports.
#[derive(Clone)]
struct RowTooltip {
    label: String,
    path: String,
    turns: u64,
    files_changed: Option<u64>,
    added: Option<u64>,
    removed: Option<u64>,
}

impl Render for RowTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut col = div()
            .max_w(px(420.))
            .flex()
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .bg(theme::nn_card_solid())
            .border_1()
            .border_color(theme::nn_line())
            .rounded(px(6.))
            .text_sm()
            .child(self.label.clone())
            .child(
                div()
                    .text_color(theme::nn_dim_ink())
                    .child(self.path.clone()),
            )
            .child(
                div()
                    .text_color(theme::nn_dim_ink())
                    .child(if self.turns == 1 {
                        "1 turn".to_string()
                    } else {
                        format!("{} turns", self.turns)
                    }),
            );
        if let Some(files) = self.files_changed {
            let mut line = format!("{files} files changed");
            if let Some(added) = self.added {
                line.push_str(&format!("  +{added}"));
            }
            if let Some(removed) = self.removed {
                line.push_str(&format!("  −{removed}"));
            }
            col = col.child(div().text_color(theme::nn_dim_ink()).child(line));
        }
        col
    }
}

/// A muted span for the row's info line (sidebar task step 2).
fn row_muted(text: impl IntoElement) -> AnyElement {
    div()
        .text_color(theme::nn_dim_ink())
        .child(text)
        .into_any_element()
}

/// The status mark of a finished session (sidebar task step 2): the glyph,
/// its colour, and the word that replaces the worked time. `completed` keeps
/// the worked time, so its word is `None`. The glyphs come from the same set
/// as the transcript markers (✓ ✗ ▶ ⋯ ○) plus the amber square.
fn end_mark(last_end: &str) -> (&'static str, Hsla, Option<&'static str>) {
    match last_end {
        "completed" => ("✓", theme::nn_cyan().alpha(0.7), None),
        "aborted" => ("■", theme::nn_amber(), Some("stopped")),
        "error" => ("✗", theme::nn_diff_del_fg(), Some("failed")),
        "max-tokens" | "step-limit" => ("⋯", theme::nn_amber(), Some("cut")),
        "open" => ("○", theme::nn_amber(), Some("interrupted")),
        _ => ("○", theme::nn_dim_ink(), None),
    }
}

/// The folder label for a sidebar row (sidebar task step 2): the cwd's last
/// path component, or "home" when the cwd is the user's home directory.
fn folder_display(cwd: &str) -> String {
    if !cwd.is_empty() {
        if let Ok(home) = std::env::var("HOME") {
            if std::path::Path::new(cwd)
                == std::path::Path::new(home.trim_end_matches('/'))
            {
                return "home".to_string();
            }
        }
    }
    folder_name(cwd)
}

/// Format a worked duration for the row's info line (sidebar task step 2):
/// "45m" under an hour, "1h 25m" above, "2h" when exact. `None` under a
/// minute — the row leaves the part out.
fn worked_label(ms: u64) -> Option<String> {
    let total_min = ms / 60_000;
    if total_min == 0 {
        return None;
    }
    let h = total_min / 60;
    let m = total_min % 60;
    Some(match (h, m) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    })
}

/// The elapsed time of a running turn (sidebar task step 2): whole minutes
/// since the turn started, "0m" at the first second. `None` when no start is
/// known.
fn elapsed_label(started: Option<Instant>) -> Option<String> {
    let started = started?;
    let secs = started.elapsed().as_secs();
    worked_label(secs.saturating_mul(1_000)).or_else(|| Some("0m".to_string()))
}

/// Days since the Unix epoch to a civil date (Howard Hinnant's
/// `civil_from_days`), for the row's "18 Dec" clock label. Returns
/// (year, month 1..=12, day 1..=31). The app has no date crate (design task
/// step 4), so the conversion is done here.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    // The era starts in March, so January and February belong to the next
    // calendar year.
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// The clock time at a row's right edge (sidebar task step 2): `HH:MM` for
/// today and yesterday, `18 Dec` for older days. `today` is today's local
/// day number and `tz_offset` the local UTC offset in seconds, both as in
/// [`local_day_number`].
fn clock_label(updated_ms: u64, tz_offset: i64, today: i64) -> String {
    let local_secs = (updated_ms as i64) / 1000 + tz_offset;
    let day = local_secs.div_euclid(86_400);
    if day < today - 1 {
        let (_year, month, mday) = civil_from_days(day);
        format!("{mday} {}", MONTHS_ABBR[(month - 1) as usize])
    } else {
        let hour = local_secs.div_euclid(3_600).rem_euclid(24);
        let minute = local_secs.div_euclid(60).rem_euclid(60);
        format!("{hour:02}:{minute:02}")
    }
}

/// The task row's children (sidebar task step 2): the status mark and the
/// label (up to two lines, then an ellipsis), then the muted
/// folder · worked · ±lines line with the clock time at the right edge. A
/// waiting session says "WAITING FOR YOU" in amber in place of the worked
/// time; any status but `completed` writes its word ("stopped", "failed",
/// "cut", "interrupted") in place of the worked time. Parts with no value
/// are left out.
fn task_row_children(row: &SessionRow, clock: &str, folder: &str, active: bool) -> Vec<AnyElement> {
    let (mark, mark_color, end_word) = if row.waiting_approval {
        ("○", theme::nn_amber(), Some("WAITING FOR YOU"))
    } else {
        end_mark(&row.last_end)
    };
    let label_line = div()
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .child(div().text_color(mark_color).child(marker_box(mark)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .line_clamp(2)
                .when(active, |this| this.font_weight(FontWeight::SEMIBOLD))
                .child(row.label.clone()),
        );
    // The info line: folder · worked (or the status word) · ±lines, then the
    // clock time at the right edge. Added lines in green, removed in red, as
    // in the changes card.
    let mut parts: Vec<AnyElement> = vec![row_muted(folder.to_string())];
    if let Some(word) = end_word {
        parts.push(row_muted(" · "));
        parts.push(
            div()
                .text_color(mark_color)
                .child(word)
                .into_any_element(),
        );
    } else if let Some(worked) = worked_label(row.worked_ms) {
        parts.push(row_muted(" · "));
        parts.push(row_muted(worked));
    }
    let has_add = row.added.is_some_and(|a| a > 0);
    let has_del = row.removed.is_some_and(|r| r > 0);
    if has_add || has_del {
        parts.push(row_muted(" · "));
        let mut diff = div().flex().flex_row().gap_1().text_sm();
        if has_add {
            diff = diff.child(
                div()
                    .text_color(theme::nn_diff_add_fg())
                    .child(format!("+{}", row.added.unwrap_or(0))),
            );
        }
        if has_del {
            diff = diff.child(
                div()
                    .text_color(theme::nn_diff_del_fg())
                    .child(format!("−{}", row.removed.unwrap_or(0))),
            );
        }
        parts.push(diff.into_any_element());
    }
    let info_line = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w_0()
                .text_sm()
                .whitespace_nowrap()
                .overflow_hidden()
                .children(parts),
        )
        .child(
            div()
                .text_color(theme::nn_dim_ink())
                .text_sm()
                .whitespace_nowrap()
                .child(clock.to_string()),
        );
    vec![label_line.into_any_element(), info_line.into_any_element()]
}

/// The running row's children (sidebar task step 2): the cyan mark and the
/// label, the "RUNNING n/m · elapsed" line from the live task list (or
/// "WAITING FOR YOU" in amber) with the clock time at the right edge, and
/// the current task item under it on one muted line. Both update live: the
/// footer tick re-renders every second while a turn runs.
fn running_row_children(
    row: &SessionRow,
    live: Option<&RunningLive>,
    clock: &str,
    active: bool,
) -> Vec<AnyElement> {
    let label_line = div()
        .flex()
        .flex_row()
        .items_start()
        .gap_2()
        .child(div().text_color(theme::nn_cyan()).child(marker_box("▶")))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .line_clamp(2)
                .when(active, |this| this.font_weight(FontWeight::SEMIBOLD))
                .child(row.label.clone()),
        );
    let status = if row.waiting_approval {
        div()
            .text_color(theme::nn_amber())
            .child("WAITING FOR YOU")
    } else {
        let mut text = String::from("RUNNING");
        if let Some(live) = live {
            if live.has_todos {
                text.push_str(&format!(" {}/{}", live.done, live.total));
            }
            if let Some(elapsed) = &live.elapsed {
                text.push_str(&format!(" · {elapsed}"));
            }
        }
        div().text_color(theme::nn_cyan()).child(text)
    };
    let status_line = div()
        .flex()
        .flex_row()
        .items_center()
        .min_w_0()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .whitespace_nowrap()
                .overflow_hidden()
                .child(status),
        )
        .child(
            div()
                .text_color(theme::nn_dim_ink())
                .text_sm()
                .whitespace_nowrap()
                .child(clock.to_string()),
        );
    let mut children = vec![label_line.into_any_element(), status_line.into_any_element()];
    if let Some(current) = live.and_then(|live| live.current.clone()) {
        children.push(
            div()
                .text_sm()
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(current)
                .into_any_element(),
        );
    }
    children
}

/// The quick chat row's children (sidebar task step 2): one muted line, the
/// label with an ellipsis, and the clock time at the right edge. No folder,
/// no mark.
fn quick_row_children(row: &SessionRow, clock: &str) -> Vec<AnyElement> {
    let line = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .text_ellipsis()
                .child(row.label.clone()),
        )
        .child(
            div()
                .text_sm()
                .text_color(theme::nn_dim_ink())
                .whitespace_nowrap()
                .child(clock.to_string()),
        );
    vec![line.into_any_element()]
}

// ---------------------------------------------------------------------------
// Design task step 4: the grouped sidebar. Rows are bucketed by the local
// date of the last update (the row text is the engine's `label`, sidebar task
// step 2). The app has no date crate, so the local UTC offset is read once
// from libc's `localtime_r` (no new crate: an `extern "C"` declaration only).
// ---------------------------------------------------------------------------

/// The four sidebar groups (design task step 4), in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarGroup {
    Today,
    Yesterday,
    Last7Days,
    Older,
}

impl SidebarGroup {
    /// The hud label that heads the group (design task step 4).
    fn label(self) -> &'static str {
        match self {
            SidebarGroup::Today => "TODAY //",
            SidebarGroup::Yesterday => "YESTERDAY //",
            SidebarGroup::Last7Days => "LAST 7 DAYS //",
            SidebarGroup::Older => "OLDER //",
        }
    }
}

/// Which group a session falls into for a given local day (design task step
/// 4). `today` is today's local day number; days at or after it are Today, the
/// day before is Yesterday, the rest within seven days are Last7Days, and
/// anything older is Older.
fn sidebar_group(row_day: i64, today: i64) -> SidebarGroup {
    if row_day >= today {
        SidebarGroup::Today
    } else if row_day == today - 1 {
        SidebarGroup::Yesterday
    } else if row_day >= today - 7 {
        SidebarGroup::Last7Days
    } else {
        SidebarGroup::Older
    }
}

/// The hud label that heads a sidebar group (design task step 4).
fn group_header(group: SidebarGroup) -> AnyElement {
    div()
        .px_3()
        .pt_3()
        .pb_1()
        .child(theme::hud_label(group.label()))
        .into_any_element()
}

/// The local UTC offset in seconds, read once from `localtime_r` (design task
/// step 4). A failed call falls back to 0 (UTC), which only shifts the group
/// boundaries by a few hours.
fn local_utc_offset_secs() -> i64 {
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(read_utc_offset_secs)
}

/// glibc's `struct tm` as laid out on x86_64 (design task step 4). Only
/// `tm_gmtoff` is read; the earlier fields keep their order so the offset
/// lands at the right place (after `tm_isdst`, 8-byte aligned).
#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const i8,
}

extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
}

/// Read the local UTC offset from `localtime_r` (design task step 4). Returns
/// 0 if the call fails or yields an implausible offset.
fn read_utc_offset_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut tm = MaybeUninit::<Tm>::uninit();
    // Safety: `localtime_r` writes through `result` and returns it; the
    // pointer is valid for the call and `tm` outlives it. `secs` is a valid
    // `time_t` (i64 on x86_64 Linux).
    let ptr = unsafe { localtime_r(&secs, tm.as_mut_ptr()) };
    if ptr.is_null() {
        return 0;
    }
    // Safety: `ptr` is non-null and points to the initialised `tm`.
    let offset = unsafe { (*ptr).tm_gmtoff };
    // A real zone offset is within ±14 h; anything else means the struct did
    // not line up, so fall back to UTC.
    if offset.abs() <= 14 * 3600 {
        offset
    } else {
        0
    }
}

/// The local day number for an instant (design task step 4): whole days since
/// the epoch at the given UTC offset. Used to bucket sessions into groups.
fn local_day_number(epoch_ms: u64, offset_secs: i64) -> i64 {
    ((epoch_ms as i64) / 1000 + offset_secs).div_euclid(86_400)
}

struct Args {
    cwd: String,
    /// True when `--cwd` was given: an explicit folder wins over the last
    /// folder used in a new session (the 2026-12-22 audit).
    cwd_explicit: bool,
    server: Option<String>,
    effort: String,
    /// True when `--effort` was given: the new-session effort then is the
    /// flag's value, else [`DEFAULT_NEW_SESSION_EFFORT`] (piece 10 step 6).
    effort_explicit: bool,
    /// True for `--test-notification`: send one notification through the
    /// app's send path, print notify-send's exit code and stderr, and
    /// exit without opening a window.
    test_notification: bool,
}

fn parse_args() -> Args {
    let mut cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".into());
    let mut cwd_explicit = false;
    let mut server = None;
    let mut effort = "low".to_string();
    let mut effort_explicit = false;
    let mut test_notification = false;
    let mut argv = std::env::args().skip(1);
    while let Some(arg) = argv.next() {
        match arg.as_str() {
            "--cwd" => {
                if let Some(v) = argv.next() {
                    cwd = resolve_cwd(&v);
                    cwd_explicit = true;
                }
            }
            "--server" => {
                if let Some(v) = argv.next() {
                    server = Some(v);
                }
            }
            "--effort" => {
                if let Some(v) = argv.next() {
                    effort = v;
                    effort_explicit = true;
                }
            }
            "--test-notification" => test_notification = true,
            other => eprintln!("dsh-app: ignoring unknown argument {other}"),
        }
    }
    Args {
        cwd,
        cwd_explicit,
        server,
        effort,
        effort_explicit,
        test_notification,
    }
}

/// `--test-notification`: send one notification through the same send
/// path the app uses ([`notify::send_blocking`] builds the same command
/// [`notify::notify_event`] builds) and exit without opening a window:
/// print notify-send's exit code and stderr. The process exit code is
/// notify-send's, or 1 when it could not be sent.
fn send_test_notification() -> i32 {
    let notification = notify::Notification {
        summary: "Done".to_string(),
        body: Some("dsh-app test notification".to_string()),
        done: true,
    };
    match notify::send_blocking(&notification) {
        Ok(report) => {
            println!(
                "notify-send exit: {}",
                report
                    .exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".to_string())
            );
            let stderr = report.stderr.trim();
            println!(
                "stderr: {}",
                if stderr.is_empty() { "-" } else { stderr }
            );
            report.exit_code.unwrap_or(1)
        }
        Err(e) => {
            eprintln!("dsh-app: cannot send: {e}");
            1
        }
    }
}

/// Absolute-ize a --cwd argument against the current directory.
fn resolve_cwd(value: &str) -> String {
    let path = std::path::Path::new(value);
    if path.is_absolute() {
        value.to_string()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .into_owned()
    }
}

/// Where to find the server binary: explicit path, else walk up from the
/// executable's directory for target/release/dsh-rs, then target/debug/dsh-rs
/// (the app lives in app/, the server in the repo root's target/), else PATH.
/// Launched from the desktop menu there is no terminal PATH, so the walk-up
/// from the executable — which does not need PATH — is what finds the
/// engine (the "desktop icon" task checked this).
fn resolve_server(explicit: Option<String>) -> String {
    if let Some(p) = explicit {
        return p;
    }
    let start: std::path::PathBuf = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    match find_server_above(&start) {
        Some(candidate) => candidate.to_string_lossy().into_owned(),
        None => "dsh-rs".to_string(),
    }
}

/// Walk `dir` and its parents for `target/{release,debug}/dsh-rs`; the
/// first hit wins. Pure — it takes the starting directory (the executable's
/// own), so a test can feed it a synthetic tree.
fn find_server_above(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dir = dir.to_path_buf();
    loop {
        for sub in ["release", "debug"] {
            let candidate = dir.join("target").join(sub).join("dsh-rs");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Asset source (piece 10 step 5): the kit's icon catalog plus the app's
/// own embedded assets — `assets/brand.svg`, the sidebar brand mark, baked
/// in at compile time so the window shows it even before the theme files
/// are copied.
struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "brand.svg" {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/brand.svg"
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
    let cwd = if args.cwd_explicit {
        args.cwd.clone()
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
            cx.bind_keys([KeyBinding::new("escape", Stop, Some(CHAT_CONTEXT))]);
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
                        view
                    })
                },
            )
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests {
    // No `use super::*`: globbing the crate root trips a rustc 1.100.0
    // recursion limit while expanding `#[test]` (the bin target is fine);
    // explicit imports keep the test target building.
    use std::time::Instant;

    use super::{
        apply_width_drag, classify_send, civil_from_days, clock_label, end_mark, elapsed_label,
        find_server_above, folder_display, format_count, is_unknown_command, local_day_number,
        local_utc_offset_secs, named_repo_path, repo_warning, resolve_reading_width,
        resolve_sidebar_width, sidebar_group, worked_label, SendKind, SidebarGroup, WidthDrag,
        WidthHandle,
    };

    // ------------------------------------------------------------------
    // Sidebar task step 2: the row helpers. The clock time, the worked
    // label, the folder display and the status marks are pure functions;
    // the civil date conversion is checked against known dates.
    // ------------------------------------------------------------------

    #[test]
    fn clock_label_shows_hh_mm_for_today_and_yesterday() {
        // 2026-12-22 is local day 20809 at offset 0.
        let today = 20_809;
        // 2026-12-22 18:24 UTC — today.
        assert_eq!(clock_label(1_797_963_840_000, 0, today), "18:24");
        // 2026-12-21 09:05 UTC — yesterday.
        assert_eq!(clock_label(1_797_843_900_000, 0, today), "09:05");
        // The same instant, five hours west (Bogota): 13:24 local.
        assert_eq!(clock_label(1_797_963_840_000, -18_000, today), "13:24");
    }

    #[test]
    fn clock_label_shows_day_and_month_for_older() {
        // 2026-12-18 10:00 UTC is four days before 2026-12-22.
        assert_eq!(clock_label(1_797_588_000_000, 0, 20_809), "18 Dec");
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(59), (1970, 3, 1));
        // A leap day: 2024-02-29 is day 19782.
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        // Today in this audit: 2026-12-22 is day 20809.
        assert_eq!(civil_from_days(20_809), (2026, 12, 22));
    }

    #[test]
    fn worked_label_formats_minutes_and_hours() {
        assert_eq!(worked_label(30_000), None);
        assert_eq!(worked_label(60_000).as_deref(), Some("1m"));
        assert_eq!(worked_label(45 * 60_000).as_deref(), Some("45m"));
        assert_eq!(worked_label(5_100_000).as_deref(), Some("1h 25m"));
        assert_eq!(worked_label(7_200_000).as_deref(), Some("2h"));
    }

    #[test]
    fn elapsed_label_needs_a_start() {
        assert_eq!(elapsed_label(None), None);
        let started = Instant::now();
        assert_eq!(elapsed_label(Some(started)).as_deref(), Some("0m"));
    }

    #[test]
    fn folder_display_shows_home_for_the_home_directory() {
        let Ok(home) = std::env::var("HOME") else {
            return;
        };
        let home = home.trim_end_matches('/').to_string();
        assert_eq!(folder_display(&home), "home");
        assert_eq!(
            folder_display(&format!("{home}/dsh-rs")),
            "dsh-rs",
            "a subfolder keeps its basename"
        );
    }

    #[test]
    fn end_mark_maps_each_reason_to_a_glyph_and_word() {
        let (glyph, _color, word) = end_mark("completed");
        assert_eq!(glyph, "✓");
        assert_eq!(word, None, "completed keeps the worked time");
        assert_eq!(end_mark("aborted").2, Some("stopped"));
        assert_eq!(end_mark("error").2, Some("failed"));
        assert_eq!(end_mark("max-tokens").2, Some("cut"));
        assert_eq!(end_mark("step-limit").2, Some("cut"));
        assert_eq!(end_mark("open").2, Some("interrupted"));
        assert_eq!(end_mark("something-new").2, None);
    }

    #[test]
    fn sidebar_group_buckets_by_local_day() {
        let today = 1000;
        assert_eq!(sidebar_group(1000, today), SidebarGroup::Today);
        assert_eq!(sidebar_group(1200, today), SidebarGroup::Today);
        assert_eq!(sidebar_group(999, today), SidebarGroup::Yesterday);
        assert_eq!(sidebar_group(998, today), SidebarGroup::Last7Days);
        assert_eq!(sidebar_group(993, today), SidebarGroup::Last7Days);
        assert_eq!(sidebar_group(992, today), SidebarGroup::Older);
    }

    #[test]
    fn local_day_number_uses_the_offset() {
        assert_eq!(local_day_number(0, 0), 0);
        assert_eq!(local_day_number(86_400_000, 0), 1);
        // 23:59:59 UTC is already the next local day one hour east of UTC.
        assert_eq!(local_day_number(86_399_999, 3_600), 1);
        // 00:00:01 UTC is still the previous local day one hour west of UTC.
        assert_eq!(local_day_number(1, -3_600), -1);
    }

    #[test]
    fn local_utc_offset_is_plausible() {
        let offset = local_utc_offset_secs();
        assert!(
            offset.abs() <= 14 * 3600,
            "implausible tz offset: {offset}"
        );
    }

    /// The 2026-12-22 audit, real case 1: "Repo: ~/dsh-rs, branch main,
    /// HEAD x" names ~/dsh-rs — the path ends at the first comma. From a
    /// session in ~/dsh-rs the task names its own folder: no warning. (The
    /// old code took the whole rest of the line as the path and warned.)
    #[test]
    fn the_repo_path_ends_at_the_first_comma() {
        assert_eq!(
            repo_warning("Repo: ~/dsh-rs, branch main, HEAD bd69c3c", "~/dsh-rs"),
            None,
            "the right folder warned because the path ran to the line end"
        );
        // The same text from another folder still warns, naming only the
        // parsed path — not the branch and HEAD suffix.
        let warning = repo_warning(
            "Repo: ~/dsh-rs, branch main, HEAD bd69c3c",
            "/tmp/other-repo",
        )
        .expect("another folder must warn");
        assert!(
            warning.contains("~/dsh-rs"),
            "the warning does not name the repo: {warning}"
        );
        assert!(
            !warning.contains("branch"),
            "the warning is not short: {warning}"
        );
    }

    /// The 2026-12-22 audit, real case 2: a session in $HOME naming a repo
    /// inside $HOME. The session folder is a parent of the named folder,
    /// which is not the session's own ground: it warns. (The old check went
    /// silent because the named path started with the session folder.)
    #[test]
    fn a_session_in_home_naming_a_sub_folder_repo_warns() {
        let home = std::env::var("HOME").unwrap_or_default();
        let warning = repo_warning("Repo: ~/dsh-rs, branch main, HEAD bd69c3c", &home)
            .expect("a session in $HOME naming ~/dsh-rs must warn");
        assert!(warning.contains("~/dsh-rs"), "{warning}");
        assert!(warning.contains(home.as_str()), "{warning}");
    }

    /// The path stops at the first comma, whitespace or line end; a trailing
    /// period is the sentence's, not the path's; quotes and backticks may
    /// hold spaces.
    #[test]
    fn the_named_path_stops_at_comma_whitespace_period_and_quote() {
        assert_eq!(named_repo_path("~/dsh-rs, branch main"), Some("~/dsh-rs"));
        assert_eq!(named_repo_path("/tmp/repo (do work)"), Some("/tmp/repo"));
        assert_eq!(named_repo_path("/tmp/repo\nmore"), Some("/tmp/repo"));
        assert_eq!(
            named_repo_path("~/dsh-rs. Do the work."),
            Some("~/dsh-rs")
        );
        assert_eq!(
            named_repo_path("\"/home/jk/my repo\", branch main"),
            Some("/home/jk/my repo")
        );
        assert_eq!(
            named_repo_path("`/home/jk/my repo`"),
            Some("/home/jk/my repo")
        );
        assert_eq!(named_repo_path(" , rest"), Some(""));
    }

    /// Silence only when the session folder is the named folder or inside
    /// it: a repo inside the session folder, and any unrelated folder, warn.
    #[test]
    fn silence_only_when_the_folder_is_the_named_folder_or_inside_it() {
        // The named folder IS the session folder: silent.
        assert_eq!(
            repo_warning("Repo: /tmp/dsh-layout-test", "/tmp/dsh-layout-test"),
            None
        );
        // The session folder is inside the named folder: silent.
        assert_eq!(repo_warning("Repo: /tmp", "/tmp/dsh-layout-test"), None);
        // The named folder is inside the session folder: warns.
        assert!(repo_warning(
            "Repo: /tmp/dsh-layout-test/sub",
            "/tmp/dsh-layout-test"
        )
        .is_some());
        // Unrelated folders: warn.
        assert!(repo_warning("Repo: /tmp/other", "/tmp/dsh-layout-test").is_some());
    }

    /// A synthetic tree: the repo root's `target/release/dsh-rs` exists,
    /// the app's own `target` carries none. Walking up from the app's
    /// directory finds the engine — that is how the menu launch, which has
    /// no terminal PATH, finds it (the "desktop icon" task).
    #[test]
    fn server_found_by_walking_up_from_the_app_directory() {
        let root = std::env::temp_dir().join(format!(
            "dsh-app-resolve-{}-found",
            std::process::id()
        ));
        let bin = root.join("target/release/dsh-rs");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"").unwrap();
        let start = root.join("app/target/release");
        assert_eq!(find_server_above(&start), Some(bin));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The debug build is found too: a tree with only the debug binary
    /// resolves to it.
    #[test]
    fn debug_build_is_found_too() {
        let root = std::env::temp_dir().join(format!(
            "dsh-app-resolve-{}-debug",
            std::process::id()
        ));
        let bin = root.join("target/debug/dsh-rs");
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"").unwrap();
        assert_eq!(find_server_above(&root), Some(bin));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// No binary anywhere in the tree: the walk returns None, and the
    /// caller falls back to the bare name on PATH.
    #[test]
    fn no_server_in_the_tree_is_none() {
        let root = std::env::temp_dir().join(format!(
            "dsh-app-resolve-{}-none",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("app/target/release")).unwrap();
        assert_eq!(find_server_above(&root.join("app/target/release")), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// `/compact` on its own, after a space, or across a line break compacts
    /// on demand; the rest of the text is the instructions to preserve.
    /// `/compactar` and a `/compact` inside a sentence stay ordinary
    /// messages.
    #[test]
    fn the_compact_command_is_recognised_only_as_the_whole_or_first_word() {
        assert_eq!(classify_send("/compact"), SendKind::Compact(None));
        assert_eq!(
            classify_send("/compact keep the API details"),
            SendKind::Compact(Some("keep the API details".to_string()))
        );
        assert_eq!(
            classify_send("/compact\nkeep the API"),
            SendKind::Compact(Some("keep the API".to_string()))
        );
        // (send() trims the text before classifying, so the input here is
        // already trimmed.)
        // "/compactar" begins with a known command: an ordinary message.
        assert_eq!(classify_send("/compactar"), SendKind::Message);
        // A "/compact" in the middle of a text is an ordinary message.
        assert_eq!(classify_send("run /compact now"), SendKind::Message);
        assert_eq!(classify_send("see /compact for details"), SendKind::Message);
        // A path is an ordinary message.
        assert_eq!(classify_send("/home/x"), SendKind::Message);
        // A plain message.
        assert_eq!(classify_send("hello"), SendKind::Message);
        // A one-word unknown slash command.
        assert_eq!(classify_send("/xyz"), SendKind::UnknownCommand);
    }

    /// The unknown-command guard: a single word starting with `/` that is
    /// neither a known command nor a path. A path (`/home/x`), a known
    /// command (`/compact`, `/compactar`), a plain word and any multi-word
    /// text are not unknown commands.
    #[test]
    fn the_unknown_command_guard() {
        assert!(is_unknown_command("/xyz"));
        assert!(is_unknown_command("/"));
        assert!(!is_unknown_command("/home/x"));
        assert!(!is_unknown_command("/compact"));
        assert!(!is_unknown_command("/compactar"));
        assert!(!is_unknown_command("hello"));
        assert!(!is_unknown_command("hello world"));
        assert!(!is_unknown_command("/compact keep this"));
        assert!(!is_unknown_command("a /xyz"));
    }

    /// The token counts in the compact line carry thousands separators.
    #[test]
    fn token_counts_get_thousands_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(92300), "92,300");
        assert_eq!(format_count(21400), "21,400");
        assert_eq!(format_count(1234567), "1,234,567");
    }

    // ------------------------------------------------------------------
    // Sidebar task step 3: the pure width functions. The reading column
    // resolves against the chat area, the sidebar against the window, and
    // a drag advances the width by the pointer travel (twice it, for the
    // centred reading column).
    // ------------------------------------------------------------------

    /// The reading width: the default 760, the preference when the chat area
    /// affords it, `chat_width - 176` as the ceiling, the 640 floor even in
    /// a chat area too narrow for it.
    #[test]
    fn reading_width_limits() {
        use super::theme;
        // A roomy chat area shows the default.
        assert_eq!(resolve_reading_width(2000., None), 760.);
        // A preference shows when the chat area affords it.
        assert_eq!(resolve_reading_width(2000., Some(900.)), 900.);
        // The ceiling: chat_width - 176 caps the preference.
        assert_eq!(resolve_reading_width(1000., Some(900.)), 824.);
        // The default fits under that ceiling unchanged.
        assert_eq!(resolve_reading_width(1000., None), 760.);
        // A chat area below 640 + 176 shows the floor, not less.
        assert_eq!(resolve_reading_width(700., None), 640.);
        assert_eq!(resolve_reading_width(700., Some(900.)), 640.);
        assert_eq!(resolve_reading_width(300., Some(900.)), 640.);
        // The exact ceiling edge.
        assert_eq!(
            resolve_reading_width(theme::READING_WIDTH_MIN + theme::READING_EDGE_BUDGET, None),
            theme::READING_WIDTH_MIN
        );
    }

    /// The sidebar width: 240..=480, limited by the window so the chat area
    /// keeps its 688 px floor when the window affords it; a window too
    /// narrow for the floor at any width shows the floor.
    #[test]
    fn sidebar_width_limits() {
        // A wide window shows the default 300.
        assert_eq!(resolve_sidebar_width(1700., None), 300.);
        // The saved preference, clamped to 240..=480.
        assert_eq!(resolve_sidebar_width(1700., Some(500.)), 480.);
        assert_eq!(resolve_sidebar_width(1700., Some(100.)), 240.);
        // Room-limited: 1000 px leaves 312 px of room, so 480 shrinks to 312.
        assert_eq!(resolve_sidebar_width(1000., Some(480.)), 312.);
        // 1400 px affords the full ceiling.
        assert_eq!(resolve_sidebar_width(1400., Some(480.)), 480.);
        // A small window: the chat floor wins, the sidebar keeps its floor.
        assert_eq!(resolve_sidebar_width(900., Some(480.)), 240.);
        assert_eq!(resolve_sidebar_width(600., None), 240.);
        // The exact edge: 688 + 240 = 928 affords the sidebar floor.
        assert_eq!(resolve_sidebar_width(928., Some(480.)), 240.);
        assert_eq!(resolve_sidebar_width(929., Some(480.)), 241.);
    }

    /// The reading drag: the centred column changes by twice the pointer
    /// travel from the press — the left handle grows moving left, the right
    /// handle grows moving right — clamped to the limits.
    #[test]
    fn reading_drag_doubles_the_travel() {
        let left = WidthDrag {
            handle: WidthHandle::ReadingLeft,
            start_width: 760.,
            origin_x: 500.,
            applied_x: 500.,
            max_width: 1284.,
            moved: false,
        };
        // 100 px left grows the column by 200.
        let (width, applied_x) = apply_width_drag(&left, 400., 640.);
        assert_eq!(width, 960.);
        assert_eq!(applied_x, 400.);
        // 100 px right shrinks by 200, floored at the minimum.
        let (width, _) = apply_width_drag(&left, 600., 640.);
        assert_eq!(width, 640.); // 760 - 200 = 560, clamped up to 640.
        // Far enough left caps at the maximum.
        let (width, _) = apply_width_drag(&left, 0., 640.);
        assert_eq!(width, 1284.); // 760 + 1000 = 1760, clamped down.

        let right = WidthDrag {
            handle: WidthHandle::ReadingRight,
            start_width: 760.,
            origin_x: 900.,
            applied_x: 900.,
            max_width: 1284.,
            moved: false,
        };
        // 50 px right grows by 100.
        let (width, _) = apply_width_drag(&right, 950., 640.);
        assert_eq!(width, 860.);
        // 50 px left shrinks by 100.
        let (width, _) = apply_width_drag(&right, 850., 640.);
        assert_eq!(width, 660.);
    }

    /// The sidebar drag: one to one with the pointer travel, clamped to
    /// 240..=the ceiling the window allows.
    #[test]
    fn sidebar_drag_is_one_to_one() {
        let drag = WidthDrag {
            handle: WidthHandle::Sidebar,
            start_width: 300.,
            origin_x: 300.,
            applied_x: 300.,
            max_width: 480.,
            moved: false,
        };
        let (width, _) = apply_width_drag(&drag, 350., 240.);
        assert_eq!(width, 350.);
        let (width, _) = apply_width_drag(&drag, 1000., 240.);
        assert_eq!(width, 480.);
        let (width, _) = apply_width_drag(&drag, 0., 240.);
        assert_eq!(width, 240.);
    }

    /// The handle limits and defaults.
    #[test]
    fn width_handle_limits_and_defaults() {
        assert_eq!(WidthHandle::ReadingLeft.min_width(), 640.);
        assert_eq!(WidthHandle::ReadingRight.min_width(), 640.);
        assert_eq!(WidthHandle::Sidebar.min_width(), 240.);
        assert_eq!(WidthHandle::ReadingLeft.default_width(), 760.);
        assert_eq!(WidthHandle::ReadingRight.default_width(), 760.);
        assert_eq!(WidthHandle::Sidebar.default_width(), 300.);
        assert!(WidthHandle::ReadingLeft.doubled_travel());
        assert!(WidthHandle::ReadingRight.doubled_travel());
        assert!(!WidthHandle::Sidebar.doubled_travel());
    }
}
