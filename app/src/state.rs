//! Maps `dsh-rs serve` NDJSON frames onto conversation items.
//!
//! Pure data: no GPUI, no I/O. The UI feeds [`AppMsg`]s (the client's event
//! pump produces them), then reads [`ChatState::items`] for rendering and
//! applies [`Changes`]/[`DeltaEffect`] to sync its entities.
//!
//! The same final items come out whether the server streamed `session.delta`
//! frames during generation or not: deltas append to per-step partial rows
//! that `assistant/message` finalizes in place (or replaces with fresh rows
//! when no partial existed). Tests below check both paths converge.

use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// What one conversation row is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemKind {
    User,
    Reasoning,
    AssistantText,
    ToolCall,
    Notice,
    /// An approval card: the server asked the user about an escalated call
    /// (piece 10 step 3). The row lives in `Item::approval`.
    Approval,
    /// Piece 11: the end-of-turn file-changes card — which files the turn
    /// changed, with their diffs. The row lives in `Item::changes`.
    FileChanges,
    /// One step of a two-agent turn: one line in the main list for each
    /// `pair/step` (and the planner's implicit plan step). The step itself
    /// lives in `ChatState::pair_steps` keyed by this item's index; the
    /// item's text is the step's title.
    AgentStep,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToolStatus {
    Running,
    Ok,
    Error,
}

/// Where an approval card stands (piece 10 step 3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApprovalStatus {
    /// Waiting for the user's answer.
    Pending,
    /// The user answered `allowed-once`.
    Allowed,
    /// The user answered `rejected`.
    Denied,
    /// An interrupt, the end of the turn, or the server's death ended the
    /// wait before any answer went out.
    Cancelled,
}

/// How the user answered a pending approval card — the wire outcome each
/// button sends. The turn grant ("Allow for this task") only appears on a
/// card whose `canGrantTurn` is true; answering it sends `allowed-turn`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ApprovalChoice {
    /// "Allow once" — `allowed-once`.
    Once,
    /// "Allow for this task" — `allowed-turn`.
    Turn,
    /// "Deny" — `rejected`.
    Deny,
}

impl ApprovalChoice {
    /// The wire outcome string.
    pub fn outcome(self) -> &'static str {
        match self {
            ApprovalChoice::Once => "allowed-once",
            ApprovalChoice::Turn => "allowed-turn",
            ApprovalChoice::Deny => "rejected",
        }
    }
}

/// Footer status. The wire `session.status` only carries `running` and
/// `idle`; `Compacting` is derived from the `compaction/start` and
/// `compaction/end` events, which bracket a compaction inside a running turn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Idle,
    Running,
    Compacting,
}

#[derive(Clone, Debug)]
pub struct ToolInfo {
    pub name: String,
    /// Compact one-line rendering of the tool's JSON arguments.
    pub args: String,
    pub status: ToolStatus,
    /// The failure note a ran `bash` call left in its result text: dsh's
    /// trailing markers (`[exit code: {n}]` when n != 0, `[killed by
    /// signal: {s}]`) as `exit {n}` / `killed by signal {s}`. `None` for
    /// every other tool and for a clean exit; the row shows ✗ with it.
    pub result_note: Option<String>,
    /// True when the call asked for a background job (`run_in_background:
    /// true`) — piece: background commands. Only these rows are driven by the
    /// job's lifecycle: the row shows "running" while the job runs and its
    /// exit code when the job ends, and the call's result ("started
    /// background job …") never flips it. A foreground `bash` call the engine
    /// happens to register as a job keeps `false`: its result drives the row
    /// as always.
    pub background: bool,
    /// The background job this row tracks, set by `job/registered` and updated
    /// by `job/settled`. `None` until the job registers — the row shows
    /// "running" from the call — and on every row that is not a background
    /// job.
    pub job: Option<JobState>,
    /// File panel part 1: the file this call names, as (full path, first
    /// line, from 1). `Some` only for `read`, `edit` and `write` calls with
    /// a `file_path`; a relative path joins the session's folder. The line
    /// is the read's `offset`, or 1 when there is none, and 1 for `edit`
    /// and `write`. The row's argument opens the file with it.
    pub file: Option<(String, usize)>,
    /// File panel part 2: what an `edit` call changes — `old_string`,
    /// `new_string` and `replace_all` (false when missing) from its
    /// arguments. `Some` only for `edit` calls that carry both strings.
    pub edit: Option<FileEdit>,
}

/// File panel part 2: what an `edit` call changes — the text it replaces
/// (`old_string`), the text it puts in its place (`new_string`) and whether
/// it replaces every place (`replace_all`, false when missing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdit {
    pub old: String,
    pub new: String,
    pub all: bool,
}

/// The state of a background job a tool row tracks (piece: background
/// commands). A row whose `bash` call asked for `run_in_background` shows
/// "running" while its job runs and the exit code when the job ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobState {
    pub job_id: String,
    /// True between `job/registered` and `job/settled`.
    pub running: bool,
    /// The settlement's `detail` once the job ended — `exit code: 0`,
    /// `signal: SIGTERM; reason`, … — `None` while running.
    pub note: Option<String>,
    /// The marker's verdict: ✓ when the job completed with exit code 0.
    pub ok: bool,
}

impl JobState {
    /// The row's marker: ⋯ while running, ✓ when it ended clean, ✗ otherwise.
    pub fn marker(&self) -> &'static str {
        if self.running {
            "⋯"
        } else if self.ok {
            "✓"
        } else {
            "✗"
        }
    }

    /// The row's note: "running" while the job runs, its exit code (the
    /// settlement detail) once it ends.
    pub fn text(&self) -> String {
        if self.running {
            "running".to_string()
        } else {
            self.note.clone().unwrap_or_default()
        }
    }
}

/// A settled job's verdict from its `job/settled` status and detail: a job
/// completed with exit code 0 is ✓; a signal, a non-zero exit or a kill is ✗.
/// A `completed` settlement with no recognisable detail counts as clean.
fn job_settled_ok(status: &str, detail: Option<&str>) -> bool {
    if status != "completed" {
        return false;
    }
    match detail.and_then(|d| d.strip_prefix("exit code: ")) {
        Some(code) => code.trim() == "0",
        None => true,
    }
}

/// The three states a `todo_write` entry can be in (dsh's task list). The
/// marker is what the card draws in front of the entry's text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    /// The marker the task-list card shows: ✓ done, ▶ in progress, ○ pending.
    pub fn marker(self) -> &'static str {
        match self {
            TodoStatus::Completed => "✓",
            TodoStatus::InProgress => "▶",
            TodoStatus::Pending => "○",
        }
    }

    /// Parse a wire status string; unknown strings are not a status.
    pub fn parse(s: &str) -> Option<TodoStatus> {
        match s {
            "pending" => Some(TodoStatus::Pending),
            "in_progress" => Some(TodoStatus::InProgress),
            "completed" => Some(TodoStatus::Completed),
            _ => None,
        }
    }
}

/// One entry of a session's task list, as a `todo_write` call carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoEntry {
    pub content: String,
    pub status: TodoStatus,
}

/// Everything the approval card shows (piece 10 step 3). The target is
/// escaped on the way in ([`escape_display`]), so the card can never hide
/// or reorder text no matter what the command contains.
#[derive(Clone, Debug)]
pub struct ApprovalInfo {
    /// The JSON-RPC request id; the answer goes back under it.
    pub request_id: i64,
    pub tool: String,
    /// The exact command/path, escaped for display.
    pub target: String,
    /// What will be done, from the call's arguments: `edit` shows its old
    /// and new text, `write` its content (piece 10 step 3). Each text is
    /// escaped and capped at eight lines with a "… N more lines" tail.
    pub details: Vec<ToolDetail>,
    /// Plain-language access the tool asks for ("outside the sandbox").
    pub access: String,
    /// The model's justification, verbatim.
    pub justification: String,
    /// The judge rule that deferred the call, e.g. `defer.sensitive-path`.
    pub rule: String,
    /// The session folder the call runs in.
    pub folder: String,
    /// The agent that asked, when the request came from a two-agent turn
    /// (`"A"` or `"B"`); `None` for a plain session.
    pub agent: Option<String>,
    /// The turn grant ("Allow for this task"): true only when the request's
    /// `canGrantTurn` said the rule may cover this ask. The card then shows
    /// the third button and the muted line under the buttons.
    pub can_grant_turn: bool,
    pub status: ApprovalStatus,
}

/// One block of the approval card's "what will be done": a label ("Old
/// text") and the escaped, line-capped text of one tool argument.
#[derive(Clone, Debug)]
pub struct ToolDetail {
    pub label: String,
    pub text: String,
}

/// Piece 11: what happened to one file during a turn. The status is the
/// wire string (`added`, `modified`, `deleted`, `renamed`); an unknown
/// status parses as [`FileChangeStatus::Modified`], the safe middle.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl FileChangeStatus {
    /// The card's one-letter marker: A, M, D, R.
    pub fn marker(self) -> &'static str {
        match self {
            FileChangeStatus::Added => "A",
            FileChangeStatus::Modified => "M",
            FileChangeStatus::Deleted => "D",
            FileChangeStatus::Renamed => "R",
        }
    }

    /// Parse a wire status string; unknown strings are not a status.
    pub fn parse(s: &str) -> Option<FileChangeStatus> {
        match s {
            "added" => Some(FileChangeStatus::Added),
            "modified" => Some(FileChangeStatus::Modified),
            "deleted" => Some(FileChangeStatus::Deleted),
            "renamed" => Some(FileChangeStatus::Renamed),
            _ => None,
        }
    }
}

/// Piece 11: one file's change inside a turn, as the `session.changes`
/// notification carries it. `diff` is the unified diff, empty when the
/// server cut it for size (`diff_cut` then marks the cut).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    /// The old path of a rename; `None` everywhere else.
    pub old_path: Option<String>,
    pub status: FileChangeStatus,
    pub added: u64,
    pub removed: u64,
    pub binary: bool,
    pub diff: String,
    pub diff_cut: bool,
}

/// Piece 11: one turn's file changes. Parsed from the `session.changes`
/// notification params (live) or from the saved `changes/turn-N.json`
/// reports (a session reopened from the sidebar). `files_cut` means the
/// server dropped files over its 200-file cap; `total_cut` means the 300 KB
/// cap dropped diffs (and possibly files) — both show as a cut mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnChanges {
    /// The turn the changes belong to (1-based, like the log's turns).
    pub turn: u64,
    pub files: Vec<FileChange>,
    /// Total added lines across every file (the server's sums, not the
    /// card's: the card never recomputes them).
    pub added: u64,
    pub removed: u64,
    pub files_cut: bool,
    pub total_cut: bool,
}

/// Parse one `session.changes` notification (or a saved report): the params
/// carry `sessionId`, `turn`, `files`, `added`, `removed`, `filesCut`,
/// `totalCut`. `None` when the params are malformed or carry no files — a
/// card with nothing in it is never shown.
pub fn parse_turn_changes(params: &Value) -> Option<TurnChanges> {
    let files = params.get("files").and_then(Value::as_array)?;
    let mut parsed = Vec::with_capacity(files.len());
    for file in files {
        let path = file.get("path").and_then(Value::as_str)?;
        let status = file
            .get("status")
            .and_then(Value::as_str)
            .and_then(FileChangeStatus::parse)
            .unwrap_or(FileChangeStatus::Modified);
        let old_path = file
            .get("oldPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        parsed.push(FileChange {
            path: path.to_string(),
            old_path,
            status,
            added: file.get("added").and_then(Value::as_u64).unwrap_or(0),
            removed: file.get("removed").and_then(Value::as_u64).unwrap_or(0),
            binary: file.get("binary").and_then(Value::as_bool).unwrap_or(false),
            diff: file
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            diff_cut: file
                .get("diffCut")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    if parsed.is_empty() {
        return None;
    }
    Some(TurnChanges {
        turn: params.get("turn").and_then(Value::as_u64).unwrap_or(0),
        files: parsed,
        added: params.get("added").and_then(Value::as_u64).unwrap_or(0),
        removed: params.get("removed").and_then(Value::as_u64).unwrap_or(0),
        files_cut: params
            .get("filesCut")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        total_cut: params
            .get("totalCut")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// File panel task (Juan 2026-12-24): the edits a unified diff holds, for
/// the file panel's marks. Git's format, three lines of context. Everything
/// before the first `@@` line is skipped; inside a hunk a run is a group of
/// consecutive `+` and `-` lines, and each run with at least one `+` line
/// gives one [`FileEdit`] (`all` false): `new` is up to three context lines
/// just before the run, its `+` lines and up to three context lines just
/// after it, joined with `"\n"`; `old` is the same context lines with the
/// `-` lines in place of the `+` ones. Context lines are the lines of the
/// same hunk that begin with a space, and the walk stops at the next run;
/// every line loses its first character. A run of only `-` lines gives
/// nothing, and lines that begin with `\ No newline` are skipped without
/// breaking a run.
pub fn edits_from_diff(diff: &str) -> Vec<FileEdit> {
    let lines: Vec<&str> = diff.lines().collect();
    // Skip everything before the first `@@` line.
    let Some(first_hunk) = lines.iter().position(|line| line.starts_with("@@")) else {
        return Vec::new();
    };
    let mut edits = Vec::new();
    let mut hunk_start = first_hunk;
    let mut i = first_hunk;
    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("@@") {
            // A hunk header: the runs below it read their own hunk only.
            hunk_start = i;
            i += 1;
            continue;
        }
        if !line.starts_with('+') && !line.starts_with('-') {
            i += 1;
            continue;
        }
        // The run: consecutive `+` and `-` lines. A `\ No newline` line is
        // skipped without breaking it.
        let run_start = i;
        let mut adds: Vec<String> = Vec::new();
        let mut dels: Vec<String> = Vec::new();
        while i < lines.len() {
            let line = lines[i];
            if let Some(stripped) = line.strip_prefix('+') {
                adds.push(stripped.to_string());
                i += 1;
            } else if let Some(stripped) = line.strip_prefix('-') {
                dels.push(stripped.to_string());
                i += 1;
            } else if line.starts_with("\\ No newline") {
                i += 1;
            } else {
                break;
            }
        }
        if adds.is_empty() {
            // A run of only `-` lines gives nothing.
            continue;
        }
        // Up to three context lines just before the run: backwards,
        // stopping at the previous run or the hunk's first line.
        let mut before: Vec<String> = Vec::new();
        let mut j = run_start;
        while j > hunk_start && before.len() < 3 {
            j -= 1;
            let line = lines[j];
            if let Some(stripped) = line.strip_prefix(' ') {
                before.push(stripped.to_string());
            } else if line.starts_with('+') || line.starts_with('-') {
                break;
            }
            // Anything else (a `\ No newline` line, say) is not context:
            // the walk goes on.
        }
        before.reverse();
        // Up to three context lines just after the run: forwards, stopping
        // at the next run or the next hunk.
        let mut after: Vec<String> = Vec::new();
        while i < lines.len() && after.len() < 3 {
            let line = lines[i];
            if let Some(stripped) = line.strip_prefix(' ') {
                after.push(stripped.to_string());
                i += 1;
            } else if line.starts_with('+')
                || line.starts_with('-')
                || line.starts_with("@@")
            {
                break;
            } else {
                i += 1;
            }
        }
        let mut new_lines = before.clone();
        new_lines.extend(adds);
        new_lines.extend(after.iter().cloned());
        let mut old_lines = before;
        old_lines.extend(dels);
        old_lines.extend(after);
        edits.push(FileEdit {
            old: old_lines.join("\n"),
            new: new_lines.join("\n"),
            all: false,
        });
    }
    edits
}

/// File panel task (Juan 2026-12-24): `path` joined to the session folder —
/// a relative path joins `cwd`, an absolute one (or an empty folder) stays
/// as given, the rule a tool row's file path follows (file panel part 1).
pub fn join_with_cwd(cwd: &str, path: &str) -> String {
    let path = std::path::Path::new(path);
    if path.is_absolute() || cwd.is_empty() {
        path.to_string_lossy().into_owned()
    } else {
        std::path::Path::new(cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: ItemKind,
    pub text: String,
    pub tool: Option<ToolInfo>,
    /// Reasoning rows start collapsed; the UI flips this on click. The
    /// file-changes card starts collapsed too and flips the same way.
    pub open: bool,
    /// Set on [`ItemKind::Approval`] rows; `None` everywhere else.
    pub approval: Option<ApprovalInfo>,
    /// Set on [`ItemKind::FileChanges`] rows (piece 11); `None` everywhere
    /// else. The card renders the list and the diffs from it.
    pub changes: Option<TurnChanges>,
    /// Window dock task STEP 4: the event time that created (or last
    /// updated) the row, in epoch milliseconds — the wire's `time` field.
    /// `None` when no event time is known. The grouped agent steps read it
    /// to time a run from its first item to its last result.
    pub time: Option<u64>,
}

/// What [`ChatState::apply`] / [`ChatState::apply_delta`] changed, so the UI
/// can sync its entities (markdown states, scroller, footer) without
/// re-deriving anything.
#[derive(Default, Debug)]
pub struct Changes {
    /// Items appended at the end of `items`, in order.
    pub appended: usize,
    /// Rows whose text was finalized in place (`assistant/message` after
    /// streaming): the UI sets the markdown state to `Item::text`.
    pub finalized: Vec<usize>,
    /// Rows whose text was cleared in place (a `reset` delta).
    pub cleared: Vec<usize>,
    /// Rows whose tool status changed (running -> ok/error).
    pub tools_changed: Vec<usize>,
    /// A new pending approval card was appended (the UI follows the end of
    /// the list and asks the window's attention).
    pub approval_shown: bool,
    /// A file-changes card was appended (piece 11): the turn ended with file
    /// changes, so the UI follows the end of the list to show the card.
    pub changes_shown: bool,
    /// Rows whose approval status changed (a pending card was cancelled).
    pub approvals_changed: Vec<usize>,
    pub status_changed: bool,
    pub error_changed: bool,
    /// A `todo_write` call replaced the session's task list: the card above
    /// the composer redraws from [`ChatState::todos`].
    pub todos_changed: bool,
    /// Agent-step items whose step changed (opened, closed, or inner work
    /// arrived): the next task redraws only these rows.
    pub agent_steps_changed: Vec<usize>,
}

/// Effect of one `session.delta` frame on the item list.
#[derive(Debug)]
pub enum DeltaEffect {
    /// The assistant-text row grew: push `text` into its markdown state.
    /// `created` means the row itself is new (the UI creates the state from
    /// `Item::text`, which already holds this delta).
    Text {
        index: usize,
        text: String,
        created: bool,
    },
    /// The reasoning row grew; its text already lives in `Item::text`
    /// (reasoning renders as plain text, no markdown state).
    Reasoning { index: usize },
    /// A `reset` delta cleared the partial text of this step's rows.
    Reset { indices: Vec<usize> },
    /// Nothing renderable (`kind: "tool"` and `"tool-args"` carry no text in
    /// this UI; tool rows come from `tool/call` events), or a frame before
    /// anything exists. The characters of a `"tool-args"` delta still count
    /// toward the live rate — they are output the step will bill tokens for.
    Ignored,
}

/// One message from the client's event pump.
pub enum AppMsg {
    /// Response to `initialize`.
    Init(Result<Value, String>),
    /// Response to `session/prompt`.
    PromptAck(Result<Value, String>),
    /// `session.status` notification: `"running"` or `"idle"`.
    Status(String),
    /// `session.event` notification: the event envelope `{type, seq, time, data}`.
    Event(Value),
    /// A server-to-client request (`approval/request`): the params carry
    /// the card's fields; the answer goes back under `id`
    /// (piece 10 step 3).
    ApprovalRequest { id: i64, params: Value },
    /// `session.changes` notification (piece 11): the params carry the
    /// turn's file changes. Appends the end-of-turn card; a notification
    /// that parses to nothing shows no card.
    SessionChanges(Value),
    /// Server process died (stdout EOF): show the error, never close silently.
    Died { reason: String },
}

/// The 2026-12-24 task: what fills the context window, from the engine's
/// `context/parts` event, sent after each assistant/message. Each field is
/// one kind of content's token count; `compact_at` is where the engine
/// summarizes and `window` the context window. `None` in [`ChatState`]
/// until the first event arrives (an old session, or one just summarized);
/// `compaction/end` clears it — the old split is no longer true.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextParts {
    pub files: u64,
    pub thinking: u64,
    pub actions: u64,
    pub yours: u64,
    pub notes: u64,
    pub rules: u64,
    pub compact_at: u64,
    pub window: u64,
}

pub struct ChatState {
    pub items: Vec<Item>,
    pub status: Status,
    pub error: Option<String>,
    /// Last stderr lines of the server process, for the death banner.
    pub stderr_tail: Vec<String>,
    /// Session folder: tool rows show `file_path` relative to it.
    pub(crate) cwd: String,

    /// Step the current partial rows belong to (from `step/start` or the
    /// first delta of the step).
    partial_step: u64,
    partial_reasoning: Option<usize>,
    partial_text: Option<usize>,
    /// callId -> ToolCall item index, to match `tool/result` back.
    tool_index: HashMap<String, usize>,
    /// approval request id -> Approval item index, to answer a card.
    approvals: HashMap<i64, usize>,
    turn_active: bool,
    /// Automatic continues of the current turn: replies cut by the token
    /// limit that the agent went on from by itself. Each one shows a muted
    /// line "(N of 2)"; a reply that was not cut — which the `tool/call`
    /// below marks — or a new turn restarts the count.
    auto_continues: u32,
    /// "Go back" task: the turn number of the turn in progress, from
    /// `turn/start`'s `data.turn`. Every `user/message` that pushes a user
    /// bubble records it in `user_turns`, so a user message can name the
    /// turn it belongs to. `turn/end` keeps the last turn's number, and
    /// [`crate::pair_state`] reads it: an agent step remembers the turn
    /// it opened in, and the dock's times and averages count the current
    /// turn's steps only.
    pub(crate) current_turn: u64,
    /// "Go back" task: the turn of every user bubble pushed so far, in
    /// order. [`turn_of_item`] maps a user item's position among the user
    /// items to its turn — the turn lives here, not on the item, since
    /// other items are inserted in the middle of the list and an index
    /// cannot be stored on it.
    user_turns: Vec<u64>,

    /// The session's task list, from its `todo_write` calls (dsh's
    /// todo_write). `None` until the first `todo_write` of the session: the
    /// card above the composer is hidden then. A `todo_write` replaces the
    /// whole list, so the card always mirrors the latest call; a session
    /// opened from the sidebar rebuilds it by folding the same events.
    pub todos: Option<Vec<TodoEntry>>,

    /// The 2026-12-21 task: a turn ended while the task list still had
    /// unfinished items — the list is stale and no item may look like it is
    /// running. The card then shows the in-progress item with the neutral
    /// pending mark and "not updated" in its header. It returns to normal
    /// at the next `todo_write` or when a new turn starts.
    pub todos_stale: bool,

    /// Piece: background commands — the session's jobs still running: each
    /// `job/registered` adds one, each `job/settled` takes one off. The
    /// footer shows "N job running" while it is above zero. It belongs to the
    /// session, so a session opened from the sidebar rebuilds it by folding
    /// the same events.
    pub running_jobs: u64,

    /// The turn grant ("Allow for this task"): active once the user answered
    /// `allowed-turn` to a card the rule may cover. The engine drops the
    /// grant when the turn ends, is stopped or fails; `turn/end` drops it
    /// here the same way, and Revoke drops it at once. The amber line above
    /// the composer shows while it holds.
    pub turn_grant_active: bool,
    /// Commands run under the grant: one per `approval/decided` with
    /// decidedBy `turn-grant` — the covered calls the loop logs. The amber
    /// line's "N commands".
    pub turn_grant_commands: u64,

    /// Piece 10 step 7: the status bar's data. Filled in `apply_event` (and
    /// `apply_delta` for the tok/s mark), so a session opened from the
    /// sidebar — whose log folds through the same events — shows them too.
    /// Total prompt + completion tokens of the last assistant/message.
    pub context_tokens: Option<u64>,
    /// The 2026-12-24 task: what fills the context window — the engine's
    /// `context/parts` split, sent after each assistant/message. `None`
    /// until the first event; `compaction/end` clears it.
    pub context_parts: Option<ContextParts>,
    /// The context detail task: the parts of the last valid `context/parts`
    /// events, newest last — the detail block's chart. The 2026-12-24 chart
    /// task: the history keeps the parts, not the `total`, so the chart can
    /// draw each step as a stack of its kinds. `compaction/end` does not
    /// clear it: the drop after a compaction is what the chart shows. At
    /// most the last 120 steps.
    pub context_history: Vec<ContextParts>,
    /// The context detail task: what weighs the most in the context now —
    /// the `context/parts` event's `largest` list, label and tokens, largest
    /// first, a path inside the session's folder shown relative to it.
    /// Empty until the first event (an older log has no `largest`);
    /// `compaction/end` clears it with `context_parts`.
    pub context_largest: Vec<(String, u64)>,
    /// Cache-read share of the prompt, in percent, of the last usage.
    pub cache_percent: Option<u8>,
    /// Status strip (STEP 3): the session's token totals — `tokens_read` the
    /// sum of `inputTokens` (new tokens only), `tokens_written` the sum of
    /// `outputTokens`, `tokens_cached` the sum of `cacheReadTokens` — over
    /// every `assistant/message` and every `compaction/summary` usage, live
    /// and folded from a saved session's log (both go through `apply_event`).
    pub tokens_read: u64,
    pub tokens_written: u64,
    pub tokens_cached: u64,
    /// The step the current turn is on (from `step/start`; 0 at `turn/start`).
    pub step: u64,
    /// True when the last turn ended with reason kind `error`.
    pub last_turn_failed: bool,
    /// Output tokens per second of the step that just finished.
    pub tok_per_s: Option<u32>,
    /// Instant of the first delta of the current step, for `tok_per_s`.
    /// `step/start` and a `reset` delta clear it; the first delta of a step
    /// (any kind, `tool` included) sets it.
    delta_start: Option<Instant>,
    /// Total output tokens of every finished step that produced a rate —
    /// the session average's numerator, beside `tok_per_s`' last step.
    rate_tokens: u64,
    /// Total time from first delta to step end of those same steps — the
    /// average's denominator. Both fold through `record_usage`, so a session
    /// opened from the sidebar rebuilds them from its log's events.
    rate_ms: u64,
    /// Window dock task STEP 3: the last 30 finished steps' rates, oldest
    /// first — the SPEED cell's column chart. `note_rate` is the only writer,
    /// so a session opened from the sidebar rebuilds the chart from its log's
    /// events like the average. A session with none shows an empty track.
    pub step_rates: Vec<u32>,
    /// Window dock task STEP 4: the start index of every agent-step run the
    /// user has opened (unfolded). Keyed by the run's first item's index —
    /// the item list only grows, so the mark survives new messages.
    pub open_step_runs: HashSet<usize>,
    /// Window dock task STEP 4: the event time (epoch milliseconds) of the
    /// last event `apply_event` saw. Rows created by a delta take it as
    /// their time — a delta carries no envelope of its own.
    pub(crate) last_event_millis: Option<u64>,
    /// The 2026-12-26 task: the live rate. A delta carries text, not
    /// tokens: the characters of every delta that is not a "reset", with
    /// the instant they arrived, over the last 1000 ms — the window
    /// [`ChatState::live_rate`] reads. A "reset", a step end and a turn
    /// end clear it.
    live_window: VecDeque<(Instant, usize)>,
    /// The characters of the step in progress (every delta that is not a
    /// "reset"). `note_rate` moves them into `finished_chars` when the
    /// step's rate is recorded; `step/start`, a "reset" and a turn end
    /// drop them.
    step_chars: u64,
    /// The characters of every finished step whose rate was recorded —
    /// the live rate's ratio denominator, beside `rate_tokens` the
    /// numerator. Both stay 0 until one step has finished with a rate.
    finished_chars: u64,
    /// Two-agent turns: the step behind each `ItemKind::AgentStep` item,
    /// keyed by the item's index. The item list only grows, so the key is
    /// stable. See [`crate::pair_state::AgentStep`].
    pub(crate) pair_steps: HashMap<usize, crate::pair_state::AgentStep>,
    /// Two-agent turns: the open step of each agent and task — an agent
    /// can have two open steps at once (a join while it still writes) —
    /// keyed by `(agent, task)`, the plan step with `task: None`, to the
    /// item index of its `AgentStep` item.
    pub(crate) pair_open: HashMap<(String, Option<usize>), usize>,
    /// Two-agent turns: the now-word clock of each agent — the word it does
    /// now and the instant its duration started — for the wide dock's NOW
    /// column. [`crate::pair_state::open_pair_rows`] updates it every frame;
    /// [`ChatState::close_all_agent_steps`] clears it when the turn ends.
    pub(crate) pair_now_clocks: HashMap<String, crate::pair_state::NowWordClock>,
    /// Two-agent turns: the last context parts and tokens of each agent, so
    /// the CONTEXT cell keeps an agent's bar and percent between two steps.
    /// Written and read by [`crate::pair_state::open_pair_rows`], kept by
    /// [`ChatState::close_all_agent_steps`] while the dock drew, cleared
    /// when a new turn starts (`turn/start`): the new turn's bars start
    /// empty until each agent's own step carries its own.
    pub(crate) pair_context_memory: HashMap<String, crate::pair_state::PairContextMemory>,
}

impl ChatState {
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            items: Vec::new(),
            status: Status::Idle,
            error: None,
            stderr_tail: Vec::new(),
            cwd: cwd.into(),
            partial_step: 0,
            partial_reasoning: None,
            partial_text: None,
            tool_index: HashMap::new(),
            approvals: HashMap::new(),
            turn_active: false,
            auto_continues: 0,
            current_turn: 0,
            user_turns: Vec::new(),
            todos: None,
            todos_stale: false,
            running_jobs: 0,
            turn_grant_active: false,
            turn_grant_commands: 0,
            context_tokens: None,
            context_parts: None,
            context_history: Vec::new(),
            context_largest: Vec::new(),
            cache_percent: None,
            tokens_read: 0,
            tokens_written: 0,
            tokens_cached: 0,
            step: 0,
            last_turn_failed: false,
            tok_per_s: None,
            delta_start: None,
            rate_tokens: 0,
            rate_ms: 0,
            step_rates: Vec::new(),
            open_step_runs: HashSet::new(),
            last_event_millis: None,
            live_window: VecDeque::new(),
            step_chars: 0,
            finished_chars: 0,
            pair_steps: HashMap::new(),
            pair_open: HashMap::new(),
            pair_now_clocks: HashMap::new(),
            pair_context_memory: HashMap::new(),
        }
    }

    /// File panel part 2: the edits of the rows whose `file` is `path` and
    /// whose status is Ok, in order — the session's `edit` calls on the
    /// file, oldest first. Rows of other statuses and without an edit
    /// contribute nothing.
    ///
    /// File panel task (Juan 2026-12-24): the FileChanges cards count too —
    /// for each file of each card whose path, joined to the session folder,
    /// is `path`, the edits of its diff. Added files (the whole file is
    /// new), Deleted files and binary ones contribute nothing. The panel's
    /// marks join the ranges that overlap, so the same change found twice
    /// gives one mark.
    pub fn edits_of(&self, path: &str) -> Vec<FileEdit> {
        let mut edits: Vec<FileEdit> = self
            .items
            .iter()
            .filter_map(|item| {
                let tool = item.tool.as_ref()?;
                let named = tool
                    .file
                    .as_ref()
                    .is_some_and(|(file_path, _)| file_path == path);
                if named && tool.status == ToolStatus::Ok {
                    tool.edit.clone()
                } else {
                    None
                }
            })
            .collect();
        for item in &self.items {
            let Some(changes) = item.changes.as_ref() else {
                continue;
            };
            for file in &changes.files {
                if file.binary
                    || matches!(
                        file.status,
                        FileChangeStatus::Added | FileChangeStatus::Deleted
                    )
                {
                    continue;
                }
                if join_with_cwd(&self.cwd, &file.path) == path {
                    edits.extend(edits_from_diff(&file.diff));
                }
            }
        }
        edits
    }

    /// Piece 10 step 6: the session's folder changed (the folder control
    /// picked one, or a sidebar row supplied it). Tool rows fold later
    /// events' paths relative to it from now on.
    pub fn set_cwd(&mut self, cwd: impl Into<String>) {
        self.cwd = cwd.into();
    }

    /// True when the transcript holds any conversation — a user message, an
    /// assistant text, reasoning or a tool call. A session with none has
    /// nothing to compact, so `/compact` answers without a round trip.
    pub fn has_messages(&self) -> bool {
        self.items.iter().any(|item| {
            matches!(
                item.kind,
                ItemKind::User
                    | ItemKind::AssistantText
                    | ItemKind::Reasoning
                    | ItemKind::ToolCall
            )
        })
    }

    /// Append one muted notice line to the transcript — the `/compact`
    /// outcome, an unknown-command warning. Returns the changes to sync.
    pub fn push_notice(&mut self, text: String) -> Changes {
        let mut ch = Changes::default();
        self.push_item(
            Item {
                kind: ItemKind::Notice,
                text,
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            },
            &mut ch,
        );
        ch
    }

    /// Apply one non-delta message. Deltas go through [`apply_delta`].
    pub fn apply(&mut self, msg: AppMsg) -> Changes {
        let mut ch = Changes::default();
        match msg {
            AppMsg::Init(Ok(_)) => {
                self.error = None;
                ch.error_changed = true;
            }
            AppMsg::Init(Err(e)) => {
                self.error = Some(format!("initialize failed: {e}"));
                ch.error_changed = true;
            }
            AppMsg::PromptAck(Ok(_)) => {}
            AppMsg::PromptAck(Err(e)) => {
                self.error = Some(format!("prompt failed: {e}"));
                ch.error_changed = true;
            }
            AppMsg::Status(s) => self.set_wire_status(&s, &mut ch),
            AppMsg::Event(env) => self.apply_event(&env, &mut ch),
            AppMsg::ApprovalRequest { id, params } => self.apply_approval_request(id, &params, &mut ch),
            AppMsg::SessionChanges(params) => self.apply_session_changes(&params, &mut ch),
            AppMsg::Died { reason } => {
                self.error = Some(reason);
                self.status = Status::Idle;
                self.turn_active = false;
                // The 2026-12-21 task: a dead server ends the turn too —
                // the task list, as of the last `todo_write`, is stale.
                self.todos_stale = todos_unfinished(&self.todos);
                ch.status_changed = true;
                ch.error_changed = true;
                // A dead server can never answer: every pending card ends.
                self.cancel_pending_approvals(&mut ch);
                // Two-agent turns: a dead server closes every open step.
                self.close_all_agent_steps(&mut ch);
            }
        }
        ch
    }

    /// Apply one `session.delta` frame. Returns the item-list change plus
    /// the render effect (text to push, rows created, text cleared).
    pub fn apply_delta(
        &mut self,
        step: u64,
        kind: &str,
        text: &str,
        now: Instant,
    ) -> (Changes, DeltaEffect) {
        let mut ch = Changes::default();
        // Piece 10 step 7: the first delta of a step marks the output start
        // for tok/s. Any kind counts (a tool's deltas stream too); a "reset"
        // restarts the step's output, so it clears the mark instead.
        if kind != "reset" && self.delta_start.is_none() {
            self.delta_start = Some(now);
        }
        // The 2026-12-26 task: the live rate's window. Every delta that is
        // not a "reset" counts its characters with its time; the window
        // keeps the last 1000 ms. The time is an argument, so the tests
        // need no sleeping.
        if kind != "reset" {
            let chars = text.chars().count();
            self.live_window.push_back((now, chars));
            while self
                .live_window
                .front()
                .is_some_and(|&(t, _)| now.duration_since(t).as_millis() > 1000)
            {
                self.live_window.pop_front();
            }
            self.step_chars += chars as u64;
        }
        if step != self.partial_step {
            // A delta from a step we never saw start (or a late frame after
            // finalization): treat it as a new step boundary.
            self.partial_step = step;
            self.partial_reasoning = None;
            self.partial_text = None;
        }
        match kind {
            "reset" => {
                // The model restarted output for this step: drop the partial
                // text. Rows stay (indices are stable); their text empties.
                // The step->row mappings stay too, so the retried call's
                // deltas refill the same rows instead of appending new ones.
                // The tok/s mark restarts with the next delta (step 7).
                self.delta_start = None;
                // The 2026-12-26 task: the reset's text never reaches the
                // output — the live rate's window and the step's character
                // count clear with it.
                self.live_window.clear();
                self.step_chars = 0;
                let mut indices = Vec::new();
                if let Some(idx) = self.partial_text {
                    self.items[idx].text.clear();
                    indices.push(idx);
                    ch.cleared.push(idx);
                }
                if let Some(idx) = self.partial_reasoning {
                    self.items[idx].text.clear();
                    indices.push(idx);
                }
                let effect = if indices.is_empty() {
                    DeltaEffect::Ignored
                } else {
                    DeltaEffect::Reset { indices }
                };
                (ch, effect)
            }
            "text" => {
                let created = self.partial_text.is_none();
                let idx = match self.partial_text {
                    Some(idx) => idx,
                    None => {
                        let idx = self.items.len();
                        let mut item = Item {
                            kind: ItemKind::AssistantText,
                            text: String::new(),
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        };
                        // Window dock task STEP 4: a delta carries no
                        // envelope; the row takes the last event's time.
                        item.time = self.last_event_millis;
                        self.items.push(item);
                        ch.appended += 1;
                        self.partial_text = Some(idx);
                        idx
                    }
                };
                self.items[idx].text.push_str(text);
                (
                    ch,
                    DeltaEffect::Text {
                        index: idx,
                        text: text.to_string(),
                        created,
                    },
                )
            }
            "reasoning" => {
                let idx = match self.partial_reasoning {
                    Some(idx) => idx,
                    None => {
                        let idx = self.items.len();
                        let mut item = Item {
                            kind: ItemKind::Reasoning,
                            text: String::new(),
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        };
                        // Window dock task STEP 4: a delta carries no
                        // envelope; the row takes the last event's time.
                        item.time = self.last_event_millis;
                        self.items.push(item);
                        ch.appended += 1;
                        self.partial_reasoning = Some(idx);
                        idx
                    }
                };
                self.items[idx].text.push_str(text);
                (
                    ch,
                    DeltaEffect::Reasoning { index: idx },
                )
            }
            // `tool` and `tool-args` deltas stream tool-call progress; this
            // UI renders tool rows from `tool/call` events, so there is
            // nothing to draw — the characters counted above are all they
            // are for (the live rate reads them).
            _ => (ch, DeltaEffect::Ignored),
        }
    }

    pub fn toggle_reasoning(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index) {
            if item.kind == ItemKind::Reasoning {
                item.open = !item.open;
            }
        }
    }

    /// Window dock task STEP 4: fold or unfold the agent-step run that
    /// starts at `index`. Returns whether the run is open after the click.
    /// The set lives on the session, keyed by the run's first item's index
    /// — the item list only grows, so an open run survives new messages.
    pub fn toggle_step_run(&mut self, index: usize) -> bool {
        if self.open_step_runs.remove(&index) {
            false
        } else {
            self.open_step_runs.insert(index);
            true
        }
    }

    /// Window dock task STEP 4: whether the agent-step run starting at
    /// `index` is open.
    pub fn step_run_open(&self, index: usize) -> bool {
        self.open_step_runs.contains(&index)
    }

    /// Window dock task STEP 4: whether a turn is still running — the run
    /// at the end of a running turn is not grouped yet.
    pub fn turn_running(&self) -> bool {
        self.turn_active
    }

    /// "Go back" task: the turn a User item belongs to. `None` when the
    /// item is not a user bubble; otherwise the number of user items
    /// before `index` picks the recorded turn at that position. The turn
    /// lives in `user_turns`, not on the item: other items are inserted in
    /// the middle of the list, so an item's index cannot be stored on it.
    pub fn turn_of_item(&self, index: usize) -> Option<u64> {
        if self.items.get(index).map(|item| item.kind) != Some(ItemKind::User) {
            return None;
        }
        let position = self
            .items[..index]
            .iter()
            .filter(|item| item.kind == ItemKind::User)
            .count();
        self.user_turns.get(position).copied()
    }

    /// Piece 11: fold or unfold a file-changes card. The card starts folded;
    /// unfolding shows the per-file rows.
    pub fn toggle_changes_card(&mut self, index: usize) {
        if let Some(item) = self.items.get_mut(index) {
            if item.kind == ItemKind::FileChanges {
                item.open = !item.open;
            }
        }
    }

    fn set_wire_status(&mut self, s: &str, ch: &mut Changes) {
        let next = match s {
            "running" => Status::Running,
            "idle" => Status::Idle,
            _ => return,
        };
        if next == Status::Idle {
            self.turn_active = false;
        } else {
            // A running status means a turn is in progress, even if the
            // turn/start event has not been seen yet.
            self.turn_active = true;
        }
        if self.status != next {
            self.status = next;
            ch.status_changed = true;
        }
    }

    fn apply_event(&mut self, env: &Value, ch: &mut Changes) {
        let Some(ty) = env.get("type").and_then(Value::as_str) else {
            return;
        };
        // Window dock task STEP 4: remember the event's time — rows created
        // by this event, and by the deltas that follow it, take it.
        self.last_event_millis =
            event_time_millis(env.get("time").unwrap_or(&Value::Null));
        let data = env.get("data").cloned().unwrap_or(Value::Null);
        match ty {
            "turn/start" => {
                self.turn_active = true;
                // "Go back" task: remember the turn the window is on —
                // every user bubble of it records this number.
                self.current_turn = data.get("turn").and_then(Value::as_u64).unwrap_or(0);
                // Step 7: a new turn restarts the step counter and clears the
                // previous turn's failure flag.
                self.step = 0;
                self.last_turn_failed = false;
                // A new turn restarts the count of automatic continues of
                // cut replies.
                self.auto_continues = 0;
                // The 2026-12-21 task: a new turn returns the task-list card
                // to normal, stale or not.
                self.todos_stale = false;
                // Two-agent turns: the new turn starts with empty context
                // bars — the last turn's memory must not show in it until
                // each agent's own step carries its own.
                self.pair_context_memory.clear();
            }
            "turn/end" => {
                // Two-agent turns: the end closes every open step.
                self.close_all_agent_steps(ch);
                self.turn_active = false;
                // The 2026-12-26 task: the turn is over — the live rate's
                // window and the step's character count clear with it.
                self.live_window.clear();
                self.step_chars = 0;
                // Sidebar task step 4 (Juan's screenshot): a closed turn
                // leaves the session idle. Live, the wire's `status: idle`
                // message confirms it a moment later; a session opened
                // from the sidebar folds its log — events only — so without
                // this a compaction inside the turn (compaction/end sets
                // Running while the turn is active) would leave the footer
                // saying "running" for a finished session.
                if self.status != Status::Idle {
                    self.status = Status::Idle;
                    ch.status_changed = true;
                }
                // The 2026-12-21 task: a turn that ends with the list still
                // unfinished leaves the card stale — no item may look like
                // it is running until the next `todo_write` or a new turn.
                self.todos_stale = todos_unfinished(&self.todos);
                // The turn is over: anything still waiting for an answer
                // (interrupt, end, error) ends as cancelled (piece 10).
                self.cancel_pending_approvals(ch);
                // The turn grant dies with the turn — the engine drops it
                // the same way — so the amber line goes away with it.
                self.turn_grant_active = false;
                self.turn_grant_commands = 0;
                let kind = data
                    .get("reason")
                    .and_then(|r| r.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // Step 7: only an `error` reason failed the turn; the footer
                // returns a failed turn's queue to the composer on this.
                self.last_turn_failed = kind == "error";
                // The muted end-of-turn line (Juan 2026-12-18). The wire kinds
                // come from session_log.rs `turn_end`: dsh's `completed`,
                // `max-tokens` and `error` (with `error.message`), dsh-rs's
                // own `step-limit`, and `aborted` for `session/interrupt`.
                // `completed` needs no line: the finished reply is visible.
                let text = match kind {
                    "aborted" | "interrupted" => Some("stopped".to_string()),
                    "max-tokens" => Some(
                        "The reply was cut at its token limit. Write \"continue\" to go on."
                            .to_string(),
                    ),
                    "step-limit" => Some(
                        "Stopped at the step limit. Write \"continue\" to go on.".to_string(),
                    ),
                    "error" => {
                        let message = data
                            .get("reason")
                            .and_then(|r| r.get("error"))
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str);
                        Some(match message {
                            Some(m) => format!("error: {m}"),
                            None => "error".to_string(),
                        })
                    }
                    _ => None,
                };
                if let Some(text) = text {
                    self.push_item(
                        Item {
                            kind: ItemKind::Notice,
                            text,
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        },
                        ch,
                    );
                }
            }
            "step/start" => {
                // Partials from the previous step are done; this step starts
                // fresh rows when its deltas or final message arrive.
                self.partial_step = data.get("step").and_then(Value::as_u64).unwrap_or(0);
                self.partial_reasoning = None;
                self.partial_text = None;
                // Step 7: the status bar's step counter follows step/start,
                // and the new step's output time starts at its first delta.
                self.step = self.partial_step;
                self.delta_start = None;
                // The 2026-12-26 task: the step before this one is done —
                // its characters left the count unless its rate recorded
                // them (`note_rate` moves them on recording).
                self.step_chars = 0;
            }
            "user/message" => {
                // dsh tags every user/message with the producer's
                // `source.kind`: "user" is what was typed in the window,
                // the producer kinds (agent-instructions, runtime-context,
                // time-context, ...) are injected context the window must
                // not display (Juan 2026-12-18). A missing kind hides too:
                // leaking an internal bubble is worse than hiding a user
                // line that, with the session writer fixed, always carries
                // a kind.
                let kind = data
                    .get("source")
                    .and_then(|source| source.get("kind"))
                    .and_then(Value::as_str);
                let text = join_content(data.get("content"));
                if kind == Some("auto-continue") {
                    // The agent went on by itself after a reply cut by the
                    // token limit: one muted line with the turn's continue
                    // count, never a user bubble.
                    self.auto_continues += 1;
                    self.push_item(
                        Item {
                            kind: ItemKind::Notice,
                            text: format!(
                                "Reply cut, going on by itself ({} of 2)",
                                self.auto_continues
                            ),
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        },
                        ch,
                    );
                } else if kind == Some("repeat-tool-reminder") {
                    // The agent made the same tool call in a row and was
                    // told to try something else: one muted notice, like
                    // the auto-continue branch, never a user bubble.
                    self.push_item(
                        Item {
                            kind: ItemKind::Notice,
                            text: "Repeated call: the agent was told to try something else".to_string(),
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        },
                        ch,
                    );
                } else if !text.is_empty() && kind == Some("user") {
                    self.push_item(
                        Item {
                            kind: ItemKind::User,
                            text,
                            tool: None,
                            open: false,
                            approval: None,
                            changes: None,
                            time: None,
                        },
                        ch,
                    );
                    // "Go back" task: the bubble records the turn it
                    // belongs to, in the order the bubbles arrive.
                    self.user_turns.push(self.current_turn);
                }
            }
            // Two-agent turns: one line per agent step, the inner work in
            // each step's own state. See `crate::pair_state`.
            "pair/step" => self.apply_pair_step(&data, ch),
            "pair/event" => self.apply_pair_event(&data, ch),
            "pair/plan" => self.apply_pair_plan(&data, ch),
            "assistant/message" => {
                // Step 7: the status bar's context, cache and tok/s come from
                // this message's usage (and the step's first-delta mark).
                self.record_usage(&data);
                self.finalize_assistant(&data, ch);
                // The 2026-12-26 task: the step is over — the live rate's
                // window clears with it.
                self.live_window.clear();
            }
            // The 2026-12-24 task: what fills the context window. The engine
            // sends it after each assistant/message; a missing `parts` or a
            // zero `window` leaves the field as it is.
            "context/parts" => {
                if let Some(parts) = self.context_parts_from(&data) {
                    self.context_parts = Some(parts);
                    // The context detail task: the event's parts join the
                    // history the detail chart draws — the 2026-12-24 chart
                    // task draws each step as a stack of its kinds, so the
                    // history keeps the parts, not the `total`. At most the
                    // last 120 steps.
                    self.context_history.push(parts);
                    if self.context_history.len() > 120 {
                        let excess = self.context_history.len() - 120;
                        self.context_history.drain(..excess);
                    }
                    // The context detail task: what weighs the most, the
                    // event's `largest` list — label and tokens, largest
                    // first. A path inside the session's folder shows
                    // relative to it, like the tool rows; an older log
                    // without `largest` leaves the list empty.
                    let mut largest: Vec<(String, u64)> = Vec::new();
                    if let Some(entries) = data.get("largest").and_then(Value::as_array) {
                        for entry in entries {
                            let Some(label) = entry.get("label").and_then(Value::as_str) else {
                                continue;
                            };
                            let tokens = entry.get("tokens").and_then(Value::as_u64).unwrap_or(0);
                            largest.push((relativize(label, &self.cwd), tokens));
                        }
                    }
                    self.context_largest = largest;
                    ch.status_changed = true;
                }
            }
            "tool/call" => {
                // A tool call only follows a reply that was not cut —
                // agent_loop.rs drops the tool calls of a cut reply — so
                // the run of cut replies is over and the count goes back to
                // 0, as `continues = 0` does in agent_loop.rs after every
                // reply that was not cut. Without this the count could say
                // "3 of 2" in a long turn: it only went back to 0 at
                // turn/start.
                self.auto_continues = 0;
                let call_id = data
                    .get("callId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let name = data
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let args = summarize_args(&name, data.get("arguments"), &self.cwd);
                // Piece: background commands — a `bash` call asking for
                // `run_in_background` starts a detached job: its row is driven
                // by the job's lifecycle (`job/registered` / `job/settled`),
                // not by the call's result.
                let background = parse_args_object(data.get("arguments"))
                    .and_then(|args| args.get("run_in_background").and_then(Value::as_bool))
                    == Some(true);
                // File panel part 1: the file the call names, for read,
                // edit and write rows — the argument opens the file beside
                // the chat with it.
                let file = parse_args_object(data.get("arguments"))
                    .and_then(|args| tool_call_file(&name, &args, &self.cwd));
                // File panel part 2: an `edit` call carrying both
                // `old_string` and `new_string` keeps what it changes, so
                // the file panel can mark the lines it touched.
                let edit = parse_args_object(data.get("arguments"))
                    .and_then(|args| tool_call_edit(&name, &args));
                // dsh's todo_write: the call's arguments carry the whole new
                // list, so the task list is replaced here as the call arrives.
                // A call whose arguments are not a `todos` array leaves the
                // list untouched (the tool would answer with an error).
                if name == "todo_write" {
                    if let Some(call_args) = parse_args_object(data.get("arguments")) {
                        if let Some(entries) = parse_todo_entries(&call_args) {
                            self.todos = Some(entries);
                            // The 2026-12-21 task: the list just arrived —
                            // it is fresh again, and the card returns to
                            // normal whatever it says.
                            self.todos_stale = false;
                            ch.todos_changed = true;
                        }
                    }
                }
                let idx = self.items.len();
                let mut item = Item {
                    kind: ItemKind::ToolCall,
                    text: String::new(),
                    tool: Some(ToolInfo {
                        name,
                        args,
                        status: ToolStatus::Running,
                        result_note: None,
                        background,
                        job: None,
                        file,
                        edit,
                    }),
                    open: false,
                    approval: None,
                    changes: None,
                    time: None,
                };
                // Window dock task STEP 4: the call's event time.
                item.time = self.last_event_millis;
                self.items.push(item);
                if !call_id.is_empty() {
                    self.tool_index.insert(call_id, idx);
                }
                ch.appended += 1;
            }
            "tool/result" => {
                let call_id = data
                    .get("message")
                    .and_then(|m| m.get("toolCallId"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        data.get("source")
                            .and_then(|s| s.get("callId"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or_default();
                let is_error = data
                    .get("message")
                    .and_then(|m| m.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || data.get("error").is_some();
                if let Some(&idx) = self.tool_index.get(call_id) {
                    // Window dock task STEP 4: the result's event time —
                    // a grouped run ends its clock at its last result.
                    self.items[idx].time = self.last_event_millis;
                    // Piece: background commands — a background job row whose
                    // job registered is owned by the job's lifecycle: its
                    // result ("started background job …") never flips it,
                    // `job/settled` does. A result with no job behind it (the
                    // cap refusal, a spawn failure) still shows.
                    let owned_by_job = self.items[idx]
                        .tool
                        .as_ref()
                        .is_some_and(|tool| tool.background && tool.job.is_some());
                    if !owned_by_job {
                        // A ran call is never an error in dsh (non-zero exits
                        // are reported, not errored), so the row reads the
                        // result text: a `bash` result ending in a failure
                        // marker gets the note the row shows ✗ with.
                        let name = self
                            .items[idx]
                            .tool
                            .as_ref()
                            .map(|tool| tool.name.clone())
                            .unwrap_or_default();
                        let result_note = if name == "bash" {
                            let text = join_content(data.get("message").and_then(|m| m.get("content")));
                            bash_result_note(&text)
                        } else {
                            None
                        };
                        if let Some(tool) = &mut self.items[idx].tool {
                            tool.status = if is_error {
                                ToolStatus::Error
                            } else {
                                ToolStatus::Ok
                            };
                            tool.result_note = result_note;
                            ch.tools_changed.push(idx);
                        }
                    }
                }
            }
            "compaction/start" => {
                self.status = Status::Compacting;
                ch.status_changed = true;
            }
            "compaction/summary" => {
                // Status strip (STEP 3): the compaction's usage joins the
                // session's token totals — read, written and cached — and
                // nothing else: the context figure, the cache share and the
                // rates follow the assistant messages only. A resumed
                // session folds the same event from its log.
                self.fold_usage_totals(&data);
            }
            "compaction/end" => {
                self.status = if self.turn_active {
                    Status::Running
                } else {
                    Status::Idle
                };
                // The 2026-12-24 task: the split is stale — compaction
                // rewrote the context, so the CONTEXT cell falls back to
                // the plain bar until the next `context/parts` arrives.
                // The largest list is stale with it.
                self.context_parts = None;
                self.context_largest.clear();
                ch.status_changed = true;
            }
            // Piece: background commands — a job registered. The count feeds
            // the footer ("N job running"); the row the call started (matched
            // by the job's tool call) tracks the job from here on.
            "job/registered" => {
                let job_id = data
                    .get("jobId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if job_id.is_empty() {
                    return;
                }
                self.running_jobs += 1;
                ch.status_changed = true;
                let call_id = data
                    .get("toolCall")
                    .and_then(|tc| tc.get("callId"))
                    .and_then(Value::as_str);
                if let Some(call_id) = call_id {
                    if let Some(&idx) = self.tool_index.get(call_id) {
                        if let Some(tool) = &mut self.items[idx].tool {
                            tool.job = Some(JobState {
                                job_id: job_id.clone(),
                                running: true,
                                note: None,
                                ok: false,
                            });
                            ch.tools_changed.push(idx);
                        }
                    }
                }
            }
            // A job ended: the count drops, and the row tracking it shows the
            // settlement's exit code (the detail) with its verdict. Only a
            // background job row lets the settlement drive its status; a
            // foreground row's result still does.
            "job/settled" => {
                let job_id = data
                    .get("jobId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if job_id.is_empty() {
                    return;
                }
                self.running_jobs = self.running_jobs.saturating_sub(1);
                ch.status_changed = true;
                let status = data
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let detail = data.get("detail").and_then(Value::as_str);
                let ok = job_settled_ok(status, detail);
                let call_id = data
                    .get("toolCall")
                    .and_then(|tc| tc.get("callId"))
                    .and_then(Value::as_str);
                if let Some(call_id) = call_id {
                    if let Some(&idx) = self.tool_index.get(call_id) {
                        if let Some(tool) = &mut self.items[idx].tool {
                            if let Some(job) = &mut tool.job {
                                if job.job_id == job_id {
                                    job.running = false;
                                    job.note = detail.map(str::to_string);
                                    job.ok = ok;
                                    if tool.background {
                                        tool.status = if ok {
                                            ToolStatus::Ok
                                        } else {
                                            ToolStatus::Error
                                        };
                                    }
                                    ch.tools_changed.push(idx);
                                }
                            }
                        }
                    }
                }
            }
            // The turn grant ("Allow for this task"): every covered call is
            // logged as an `approval/decided` with decidedBy `turn-grant` —
            // the amber line above the composer counts them. A session
            // folded from a log counts the same events; its `turn/end`
            // (which every closed turn carries) drops the count again.
            "approval/decided"
                if data
                    .get("decidedBy")
                    .and_then(Value::as_str)
                    == Some("turn-grant") =>
            {
                self.turn_grant_commands += 1;
            }
            // Everything else (request headers, step/end, the other
            // approval/* session events) has no row in this step's UI: the
            // approval card comes from the `approval/request` JSON-RPC
            // request itself, not from the `approval/asked` event.
            _ => {}
        }
    }

    /// Status strip (STEP 3): fold one event's `usage` into the session's
    /// token totals only — `tokens_read` (new tokens), `tokens_written` and
    /// `tokens_cached`. The context figure, the cache share and the rates are
    /// untouched: a compaction's usage is not a step's prompt.
    pub(crate) fn fold_usage_totals(&mut self, data: &Value) {
        let Some(usage) = data.get("usage").filter(|u| u.is_object()) else {
            return;
        };
        let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        self.tokens_read = self.tokens_read.saturating_add(field("inputTokens"));
        self.tokens_written = self.tokens_written.saturating_add(field("outputTokens"));
        self.tokens_cached = self.tokens_cached.saturating_add(field("cacheReadTokens"));
    }

    /// Step 7: fold one `assistant/message`'s usage into the status bar. The
    /// wire shape comes from session_log.rs `usage_of` / dsh-protocol's
    /// `Usage`: `inputTokens`, `outputTokens`, and `cacheReadTokens` only
    /// when positive. A message without usage leaves context, cache and
    /// tok/s at their old values; so does a zero cache-read denominator.
    fn record_usage(&mut self, data: &Value) {
        let Some(usage) = data.get("usage").filter(|u| u.is_object()) else {
            return;
        };
        let field = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
        let input = field("inputTokens");
        let cache_read = field("cacheReadTokens");
        let output = field("outputTokens");
        // Status strip (STEP 3): the session's token totals. New tokens only
        // count as read — cache reads live in their own total, for the
        // strip's tooltip.
        self.tokens_read = self.tokens_read.saturating_add(input);
        self.tokens_written = self.tokens_written.saturating_add(output);
        self.tokens_cached = self.tokens_cached.saturating_add(cache_read);
        self.context_tokens = Some(input + cache_read + output);
        let prompt = input + cache_read;
        if let Some(percent) = cache_read.saturating_mul(100).checked_div(prompt) {
            self.cache_percent = Some(percent as u8);
        }
        // tok/s needs the step's output mark; a message with no deltas (a
        // replayed log) has none, so the rate keeps its old value.
        if let Some(start) = self.delta_start {
            self.note_rate(output, start.elapsed());
        }
    }

    /// The 2026-12-24 task: parse one `context/parts` event's `data`. The
    /// split's `window` and `compactAt` sit beside the `parts` object, which
    /// carries one token count per kind. `None` when `parts` is missing or
    /// not an object, or when `window` is zero — the caller then leaves
    /// [`ChatState::context_parts`] as it is.
    fn context_parts_from(&self, data: &Value) -> Option<ContextParts> {
        let parts = data.get("parts").filter(|p| p.is_object())?;
        let window = data.get("window").and_then(Value::as_u64).unwrap_or(0);
        if window == 0 {
            return None;
        }
        let field = |key: &str| parts.get(key).and_then(Value::as_u64).unwrap_or(0);
        Some(ContextParts {
            files: field("files"),
            thinking: field("thinking"),
            actions: field("actions"),
            yours: field("yours"),
            notes: field("notes"),
            rules: field("rules"),
            compact_at: data.get("compactAt").and_then(Value::as_u64).unwrap_or(0),
            window,
        })
    }

    /// Fold one finished step's output sample. The step's rate becomes the
    /// footer's tok/s; its output tokens and its time — first delta to step
    /// end — join the session average. A step under the sample floor (a
    /// short blip) joins neither, so neither number goes noisy. The rate also
    /// joins the SPEED cell's column chart (window dock task STEP 3), which
    /// keeps the last [`ChatState::step_rates`] — at most 30.
    pub(crate) fn note_rate(&mut self, output: u64, elapsed: Duration) {
        let Some(rate) = tok_rate(output, elapsed) else {
            return;
        };
        self.tok_per_s = Some(rate);
        self.rate_tokens = self.rate_tokens.saturating_add(output);
        self.rate_ms = self.rate_ms.saturating_add(elapsed.as_millis() as u64);
        // The 2026-12-26 task: the characters this step streamed join the
        // live rate's ratio denominator — this is the step that finished.
        self.finished_chars += self.step_chars;
        self.step_chars = 0;
        self.step_rates.push(rate);
        if self.step_rates.len() > 30 {
            let excess = self.step_rates.len() - 30;
            self.step_rates.drain(..excess);
        }
    }

    /// The session average: total output tokens over total time from first
    /// delta to step end, across every finished step of the session that
    /// produced a rate. `None` while no step has.
    pub fn avg_tok_per_s(&self) -> Option<u32> {
        avg_rate(self.rate_tokens, self.rate_ms)
    }

    /// The two-agent dock's average inputs: this state's accumulated output
    /// tokens (`rate_tokens`) and writing time (`rate_ms`), the numerator
    /// and denominator of [`ChatState::avg_tok_per_s`]. The two-agent dock
    /// adds them up over an agent's steps before [`avg_rate`].
    pub(crate) fn rate_totals(&self) -> (u64, u64) {
        (self.rate_tokens, self.rate_ms)
    }

    /// The 2026-12-26 task: tokens per character — the output tokens over
    /// the characters of the session's finished steps; `0.28` until one
    /// step has finished (a rough figure for this model).
    fn tokens_per_char(&self) -> f32 {
        if self.finished_chars > 0 && self.rate_tokens > 0 {
            self.rate_tokens as f32 / self.finished_chars as f32
        } else {
            0.28
        }
    }

    /// The 2026-12-26 task: the live rate — the tokens per second the
    /// stream is producing now, estimated from characters: the window's
    /// characters (the last 1000 ms) times tokens per character, over the
    /// window's real length in seconds. `None` before 200 ms of deltas —
    /// too little to estimate — and `None` when the last delta is older
    /// than 600 ms — the stream paused. The time is an argument, so the
    /// tests need no sleeping.
    pub fn live_rate(&self, now: Instant) -> Option<f32> {
        // Two-agent turns: the main rate is the sum of the open steps'
        // rates (the main state itself gets no deltas while they run).
        if !self.pair_open.is_empty() {
            let mut total = 0.0f32;
            let mut any = false;
            for &index in self.pair_open.values() {
                if let Some(step) = self.pair_steps.get(&index) {
                    if let Some(rate) = step.inner.live_rate(now) {
                        total += rate;
                        any = true;
                    }
                }
            }
            return if any { Some(total) } else { None };
        }
        // The last delta older than 600 ms: the stream paused.
        let last = self.live_window.back()?.0;
        if now.duration_since(last).as_secs_f32() > 0.6 {
            return None;
        }
        // The window: the entries of the last 1000 ms, newest first — the
        // break stops at the first entry too old, since older entries are.
        let mut chars = 0usize;
        let mut oldest: Option<Instant> = None;
        for &(t, c) in self.live_window.iter().rev() {
            if now.duration_since(t).as_millis() > 1000 {
                break;
            }
            chars += c;
            oldest = Some(t);
        }
        let oldest = oldest?;
        let span = now.duration_since(oldest);
        // Before 200 ms of deltas: too little to estimate.
        if span.as_millis() < 200 {
            return None;
        }
        Some(chars as f32 * self.tokens_per_char() / span.as_secs_f32())
    }

    /// Finalize a step's `assistant/message`: partial rows (deltas on) get
    /// the final text in place; without partials (deltas off) fresh rows are
    /// appended. `tool-call` blocks are skipped: the `tool/call` event owns
    /// the tool row, and rendering both would duplicate every call.
    fn finalize_assistant(&mut self, data: &Value, ch: &mut Changes) {
        let Some(message) = data.get("message") else {
            return;
        };
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks {
            let bty = block.get("type").and_then(Value::as_str).unwrap_or_default();
            let text = block
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            match bty {
                "reasoning" => {
                    if let Some(idx) = self.partial_reasoning.take() {
                        self.items[idx].text = text;
                        ch.finalized.push(idx);
                    } else {
                        self.push_item(
                            Item {
                                kind: ItemKind::Reasoning,
                                text,
                                tool: None,
                                open: false,
                                approval: None,
                                changes: None,
                                time: None,
                            },
                            ch,
                        );
                    }
                }
                "text" => {
                    if let Some(idx) = self.partial_text.take() {
                        self.items[idx].text = text;
                        ch.finalized.push(idx);
                    } else {
                        self.push_item(
                            Item {
                                kind: ItemKind::AssistantText,
                                text,
                                tool: None,
                                open: false,
                                approval: None,
                                changes: None,
                                time: None,
                            },
                            ch,
                        );
                    }
                }
                "tool-call" => {}
                _ => {}
            }
        }
    }

    pub(crate) fn push_item(&mut self, mut item: Item, ch: &mut Changes) {
        // Window dock task STEP 4: a row created without a time of its own
        // takes the last event's time.
        if item.time.is_none() {
            item.time = self.last_event_millis;
        }
        self.items.push(item);
        ch.appended += 1;
    }

    /// Build the approval card from an `approval/request`'s params. A
    /// request id already on the list is ignored: one card per request.
    fn apply_approval_request(&mut self, id: i64, params: &Value, ch: &mut Changes) {
        if self.approvals.contains_key(&id) {
            return;
        }
        let str_field = |name: &str| {
            params
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let folder = params
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.cwd)
            .to_string();
        let mode = str_field("mode");
        let tool = str_field("toolName");
        // What will be done, from the arguments the server sent with the
        // request (piece 10 step 3): never read from disk.
        let details = approval_details(&tool, params.get("arguments"));
        let idx = self.items.len();
        self.items.push(Item {
            kind: ItemKind::Approval,
            text: String::new(),
            tool: None,
            open: false,
            approval: Some(ApprovalInfo {
                request_id: id,
                tool,
                target: escape_display(&str_field("target")),
                details,
                access: access_phrase(&mode),
                justification: str_field("justification"),
                rule: str_field("rule"),
                folder,
                // The turn grant (piece: allow for this task): the card may
                // offer "Allow for this task" only when the rule says the
                // ask may be covered. An old server sends no such field.
                can_grant_turn: params
                    .get("canGrantTurn")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                agent: params
                    .get("agent")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string()),
                status: ApprovalStatus::Pending,
            }),
            changes: None,
            time: None,
        });
        self.approvals.insert(id, idx);
        ch.appended += 1;
        ch.approval_shown = true;
    }

    /// Piece 11: apply one `session.changes` notification. The card is
    /// appended at the end of the transcript — where the turn just ended.
    /// A notification that parses to no files shows no card and changes
    /// nothing (the server only sends non-empty reports, but a saved report
    /// or a hand-crafted frame must not create an empty card).
    fn apply_session_changes(&mut self, params: &Value, ch: &mut Changes) {
        let Some(changes) = parse_turn_changes(params) else {
            return;
        };
        self.items.push(Item {
            kind: ItemKind::FileChanges,
            text: String::new(),
            tool: None,
            open: false,
            approval: None,
            changes: Some(changes),
            time: None,
        });
        ch.appended += 1;
        ch.changes_shown = true;
    }

    /// Answer a pending approval card. Returns false when the card was not
    /// pending (already answered, cancelled, or an unknown id), so a second
    /// click changes nothing.
    pub fn answer_approval(&mut self, request_id: i64, allow: bool) -> bool {
        let Some(&idx) = self.approvals.get(&request_id) else {
            return false;
        };
        let Some(approval) = self
            .items
            .get_mut(idx)
            .and_then(|item| item.approval.as_mut())
        else {
            return false;
        };
        if approval.status != ApprovalStatus::Pending {
            return false;
        }
        approval.status = if allow {
            ApprovalStatus::Allowed
        } else {
            ApprovalStatus::Denied
        };
        true
    }

    /// True while any approval card waits for the user (footer + attention).
    pub fn waiting_for_approval(&self) -> bool {
        self.items.iter().any(|item| {
            item.approval
                .as_ref()
                .is_some_and(|a| a.status == ApprovalStatus::Pending)
        })
    }

    /// Cancel every pending card: an interrupt, the end of a turn, or the
    /// server's death all end the wait (piece 10 step 3).
    /// Cancel every pending approval card (piece 10 step 3): an interrupt
    /// or a dead server ends the turn, so no answer will ever arrive for
    /// these requests. Records each cancelled item in `ch`.
    pub fn cancel_pending_approvals(&mut self, ch: &mut Changes) {
        let indices: Vec<usize> = self.approvals.values().copied().collect();
        for idx in indices {
            let Some(approval) = self
                .items
                .get_mut(idx)
                .and_then(|item| item.approval.as_mut())
            else {
                continue;
            };
            if approval.status == ApprovalStatus::Pending {
                approval.status = ApprovalStatus::Cancelled;
                ch.approvals_changed.push(idx);
            }
        }
    }
}

/// Escape the characters that can hide or reorder text on the approval card
/// (piece 10 step 3): C0/C1 control characters and DEL become `\xNN`, the
/// bidirectional format characters become `\u{XXXX}`. Newlines are kept so
/// multi-line commands stay readable; every other control character is
/// shown escaped, never interpreted.
pub fn escape_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        match ch {
            '\n' => out.push('\n'),
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                out.push_str(&format!("\\u{{{:x}}}", code));
            }
            _c if code < 0x20 || code == 0x7f || (0x80..=0x9f).contains(&code) => {
                out.push_str(&format!("\\x{code:02x}"));
            }
            c => out.push(c),
        }
    }
    out
}

/// Plain-language access for the card: the user reads what the tool asks
/// for, not the mode's name (Juan, piece 10 step 3).
fn access_phrase(mode: &str) -> String {
    match mode {
        "danger-full-access" => "outside the sandbox".to_string(),
        "workspace-write" => "the workspace folder".to_string(),
        other => other.to_string(),
    }
}

/// The plain sentence the card shows under "Why you are asked:" for each
/// defer rule dsh-guard can return (piece 10 step 3). `None` for a rule
/// this client does not know: the card then shows the rule's raw name.
pub fn defer_sentence(rule: &str) -> Option<&'static str> {
    let sentence = match rule {
        "defer.always-user-tool" => "this tool always asks you before it runs",
        "defer.arguments-unresolvable" => {
            "the arguments could not be resolved, so the judge cannot check them"
        }
        "defer.bash-unparseable" => "the command could not be parsed safely",
        "defer.bash.chmod-chown-R-outside-home" => {
            "this command recursively changes ownership or permissions outside your home folder"
        }
        "defer.bash.dd" => "this command writes raw data to a disk or device",
        "defer.bash.git-push-force" => {
            "this command force-pushes and rewrites the remote history"
        }
        "defer.bash.git-reset-hard" => "this command discards uncommitted changes",
        "defer.bash.mkfs" => "this command creates a filesystem, erasing the target",
        "defer.bash.pipe-to-shell" => "this command pipes its output straight into a shell",
        "defer.bash.rm-recursive-force" => "this command force-deletes files recursively",
        "defer.bash.sensitive-path" => "this command touches a path that may hold secrets",
        "defer.bash.sudo" => "this command runs with root privileges",
        "defer.escalation-mode" => "the requested sandbox mode is not one this client offers",
        "defer.escalation-outside-home" => "the target is outside your home folder",
        "defer.escalation-target-unknown" => {
            "where the escalated operation points could not be determined"
        }
        "defer.sensitive-path" => "this file may hold secrets",
        "defer.unknown-tool" => "the judge does not know this tool",
        _ => return None,
    };
    Some(sentence)
}

/// The "what will be done" blocks of an approval card, from the request's
/// `arguments` (piece 10 step 3): `edit` shows its old and new text,
/// `write` its content. `bash` carries none — its command already rides
/// the target — and neither does any other tool.
fn approval_details(tool: &str, arguments: Option<&Value>) -> Vec<ToolDetail> {
    let Some(Value::Object(args)) = arguments else {
        return Vec::new();
    };
    let field = |name: &str| args.get(name).and_then(Value::as_str).map(str::to_string);
    let detail = |label: &str, text: String| ToolDetail {
        label: label.to_string(),
        text: clamp_lines(&escape_display(&text), 8),
    };
    match tool {
        "edit" => match (field("old_string"), field("new_string")) {
            (Some(old), Some(new)) => vec![detail("Old text", old), detail("New text", new)],
            _ => Vec::new(),
        },
        "write" => field("content")
            .map(|content| vec![detail("Content", content)])
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Keep at most `max` lines; a longer text ends with a "… N more lines"
/// tail, N the number of dropped lines (piece 10 step 3).
fn clamp_lines(text: &str, max: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= max {
        return text.to_string();
    }
    let mut out = lines[..max].join("\n");
    out.push('\n');
    out.push_str(&format!("… {} more lines", lines.len() - max));
    out
}

/// Concatenate the text blocks of a message `content` array.
fn join_content(content: Option<&Value>) -> String {
    let Some(Value::Array(blocks)) = content else {
        return String::new();
    };
    let mut out = String::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(t);
            }
        }
    }
    out
}

/// The failure note of a ran `bash` result, read from its trailing marker
/// (dsh renders the markers last, bash_output.rs): `[exit code: {n}]` only
/// when n != 0, or `[killed by signal: {s}]`. Returns `exit {n}` /
/// `killed by signal {s}`, or `None` when the result ends clean — a zero
/// exit carries no marker at all.
fn bash_result_note(text: &str) -> Option<String> {
    let last = text.lines().last()?.trim_end();
    if let Some(code) = last.strip_prefix("[exit code: ").and_then(|s| s.strip_suffix(']')) {
        return Some(format!("exit {code}"));
    }
    if let Some(signal) =
        last.strip_prefix("[killed by signal: ").and_then(|s| s.strip_suffix(']'))
    {
        return Some(format!("killed by signal {signal}"));
    }
    None
}

/// Compact one-line argument summary for a tool row (Juan 2026-12-18).
///
/// The wire carries the arguments as a JSON *string* (`ToolCallData` in
/// dsh-protocol); parse it once here and never show raw JSON. Per tool:
/// `bash` shows its `description`; `read`, `edit` and `write` show
/// `file_path` relative to the session folder; `grep` and `glob` show the
/// pattern and the path; any other tool shows the first short string value.
/// Unparseable or missing arguments show nothing: the row is the name alone.
fn summarize_args(name: &str, arguments: Option<&Value>, cwd: &str) -> String {
    let Some(args) = parse_args_object(arguments) else {
        return String::new();
    };
    match name {
        "bash" => str_field(&args, "description"),
        "read" | "edit" | "write" => relative_path(&args, cwd),
        "grep" | "glob" => {
            let pattern = str_field(&args, "pattern");
            if pattern.is_empty() {
                return String::new();
            }
            let path = str_field(&args, "path");
            if path.is_empty() {
                pattern
            } else {
                format!("{pattern} in {path}")
            }
        }
        _ => first_short_string(&args),
    }
}

/// Parse the call's arguments. The wire sends them as a JSON string; an
/// object (the shape older frames and the tests use) is taken as-is.
/// Anything else is unparseable: the caller shows the tool name alone.
fn parse_args_object(arguments: Option<&Value>) -> Option<Value> {
    match arguments? {
        Value::String(text) => serde_json::from_str(text).ok(),
        value @ Value::Object(_) => Some(value.clone()),
        _ => None,
    }
}

/// Parse the `todos` array of a `todo_write` call's arguments (dsh's task
/// list). `None` when the arguments carry no `todos` array: not a list
/// update, so the caller leaves the list untouched. Each entry needs a
/// `content` string and a known `status`; an entry missing either is skipped,
/// so one malformed entry never breaks the card.
fn parse_todo_entries(args: &Value) -> Option<Vec<TodoEntry>> {
    let todos = args.get("todos")?.as_array()?;
    let mut entries = Vec::with_capacity(todos.len());
    for item in todos {
        let Some(content) = item.get("content").and_then(Value::as_str) else {
            continue;
        };
        let Some(status) = item
            .get("status")
            .and_then(Value::as_str)
            .and_then(TodoStatus::parse)
        else {
            continue;
        };
        entries.push(TodoEntry {
            content: content.to_string(),
            status,
        });
    }
    Some(entries)
}

/// The task-list card's header count: how many entries are done of how many
/// there are, "3 of 7" (Juan's task list). Pure so the card and its tests
/// read the same number. The composer's task line now reads "TASK n/m"
/// instead, so this is kept and unit-tested but no longer drawn.
#[allow(dead_code)]
pub fn todo_header(todos: &[TodoEntry]) -> String {
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    format!("{done} of {}", todos.len())
}

/// Whether the task list still has items that are not done (the 2026-12-21
/// task): `None` (no list yet) is not unfinished. A turn that ends with such
/// a list leaves the card stale — no item may look like it is running.
pub fn todos_unfinished(todos: &Option<Vec<TodoEntry>>) -> bool {
    todos
        .as_ref()
        .is_some_and(|list| list.iter().any(|t| t.status != TodoStatus::Completed))
}

/// The status the card shows for an entry (the 2026-12-21 task): while the
/// card is stale — a turn ended with the list unfinished — the in-progress
/// entry takes the pending mark, so no item looks like it is running. A
/// fresh card shows every entry as it is.
pub fn todo_shown_status(status: TodoStatus, stale: bool) -> TodoStatus {
    if stale && status == TodoStatus::InProgress {
        TodoStatus::Pending
    } else {
        status
    }
}

/// The task-list card's header when the turn ended with the list still
/// unfinished (the 2026-12-21 task): the count plus "not updated", e.g.
/// "1 of 4 - not updated". Pure so the card and its tests read the same
/// text. Superseded by the "TASK n/m" task line; kept and unit-tested.
#[allow(dead_code)]
pub fn todo_header_not_updated(todos: &[TodoEntry]) -> String {
    format!("{} - not updated", todo_header(todos))
}

/// STEP 1 of the status strip task: whether an item's text starts with
/// "STEP <number>" — the word `STEP`, whitespace, then a digit ("STEP 3/4").
/// Such items are the counted ones of a numbered list; anything else (a
/// lowercase "step", "STEP" without a number) does not count.
pub fn item_starts_with_step_number(content: &str) -> bool {
    let Some(rest) = content.strip_prefix("STEP") else {
        return false;
    };
    let mut chars = rest.chars();
    match chars.next() {
        Some(c) if c.is_whitespace() => {}
        _ => return false,
    }
    matches!(chars.next(), Some(c) if c.is_ascii_digit())
}

/// The display strip of a counted item's step prefix (window dock task
/// STEP 2): the counter beside the item already says "STEP 3/4", so the
/// item text repeating "STEP 3/4" is noise. When the text starts with the
/// counted "STEP <number>[/<number>]" token, the token comes back removed
/// together with the separator that follows it (whitespace, colon or a
/// dash); the rest stands as it is. Anything else — including text that is
/// not a counted item of a numbered list — comes back unchanged. Display
/// only: the stored item text keeps its prefix.
pub fn strip_step_prefix(content: &str) -> String {
    let Some(rest) = content.strip_prefix("STEP") else {
        return content.to_string();
    };
    // Whitespace, then the number.
    let after_space = rest.trim_start();
    if after_space.len() == rest.len() {
        return content.to_string();
    }
    let digits_end = after_space
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after_space.len());
    if digits_end == 0 {
        return content.to_string();
    }
    let mut after = &after_space[digits_end..];
    // The optional "/<number>".
    if let Some(rest) = after.strip_prefix('/') {
        let total_end = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if total_end == 0 {
            return content.to_string();
        }
        after = &rest[total_end..];
    }
    // The separator that follows — whitespace, colon or dash — then
    // whitespace; what is left is the item's text.
    after
        .trim_start_matches([' ', '\t', ':', '—', '-'])
        .trim_start()
        .to_string()
}

/// The task list's step count (STEP 1 of the status strip task), one pure
/// result the composer's task line, the sidebar's running row and the time
/// estimate read, so all three show the same numbers.
///
/// Counting: when one or more items start with "STEP <number>", only those
/// count — the other items stay in the list but are not counted; otherwise
/// every item counts. `current` is the 1-based position of the in-progress
/// counted item, or the first pending one when none is in progress (`total`
/// when all are done). `progress` is (completed + 0.5) / total, at most
/// 0.97, and 1 when all are done. `half` is the 0-based index of the
/// half-lit segment of the bar — the current item's — or `None` when the
/// list is stale (the turn ended) or all are done.
pub struct StepCount {
    /// The word the line leads with: "STEP" for a numbered list, "TASK"
    /// otherwise, "DONE" when every counted item is completed.
    pub word: &'static str,
    /// Counted items completed.
    pub completed: usize,
    /// Counted items: the "STEP <number>" ones when the list has any, else
    /// every item.
    pub total: usize,
    /// 1-based position of the current counted item (see [`StepCount`]).
    pub current: usize,
    /// The current item's text, for the lines that show it; `None` when all
    /// counted items are done.
    pub current_content: Option<String>,
    /// (completed + 0.5) / total, at most 0.97; 1 when all are done.
    pub progress: f64,
    /// 0-based index of the half-lit segment, or `None` when stale or done.
    pub half: Option<usize>,
}

/// The pure step count behind [`StepCount`]. `stale` is the list's staleness
/// (a turn ended with items unfinished): it only darkens the bar's half
/// segment. `None` when there is nothing to count.
pub fn step_count(todos: &[TodoEntry], stale: bool) -> Option<StepCount> {
    let numbered = todos
        .iter()
        .any(|t| item_starts_with_step_number(&t.content));
    let counted: Vec<&TodoEntry> = if numbered {
        todos
            .iter()
            .filter(|t| item_starts_with_step_number(&t.content))
            .collect()
    } else {
        todos.iter().collect()
    };
    let total = counted.len();
    if total == 0 {
        return None;
    }
    let completed = counted
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    let all_done = completed == total;
    let current = if all_done {
        total
    } else {
        // The in-progress counted item; the first pending one when no item
        // is in progress. With something unfinished there is always one.
        counted
            .iter()
            .position(|t| t.status == TodoStatus::InProgress)
            .or_else(|| counted.iter().position(|t| t.status == TodoStatus::Pending))
            .map(|position| position + 1)
            .unwrap_or(total)
    };
    let current_content = if all_done {
        None
    } else {
        counted
            .iter()
            .find(|t| t.status == TodoStatus::InProgress)
            .or_else(|| counted.iter().find(|t| t.status == TodoStatus::Pending))
            .map(|t| t.content.clone())
    };
    let progress = if all_done {
        1.0
    } else {
        (((completed as f64) + 0.5) / (total as f64)).min(0.97)
    };
    let half = if stale || all_done {
        None
    } else {
        Some(current - 1)
    };
    let word = if all_done {
        "DONE"
    } else if numbered {
        "STEP"
    } else {
        "TASK"
    };
    Some(StepCount {
        word,
        completed,
        total,
        current,
        current_content,
        progress,
        half,
    })
}

fn str_field(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `file_path` relative to the session folder when it lives under it; the
/// path as given otherwise (relative, or absolute but outside the folder).
fn relative_path(args: &Value, cwd: &str) -> String {
    let Some(path) = args.get("file_path").and_then(Value::as_str) else {
        return String::new();
    };
    relativize(path, cwd)
}

/// `path` relative to the session folder when it lives under it; the path
/// as given otherwise (relative, or absolute but outside the folder). A
/// string that is no path under the folder — a bash command, say — comes
/// back as given.
fn relativize(path: &str, cwd: &str) -> String {
    let path = std::path::Path::new(path);
    if !cwd.is_empty() {
        if let Ok(relative) = path.strip_prefix(cwd) {
            return relative.to_string_lossy().into_owned();
        }
    }
    path.to_string_lossy().into_owned()
}

/// File panel part 1: the file a tool call names — (full path, first line,
/// from 1) — for a `read`, `edit` or `write` call that carries a
/// `file_path`; `None` for every other call and one without it. A relative
/// path joins the session's folder; the first line is the read's `offset`,
/// 1 when there is none, and 1 for `edit` and `write`.
fn tool_call_file(name: &str, args: &Value, cwd: &str) -> Option<(String, usize)> {
    if !matches!(name, "read" | "edit" | "write") {
        return None;
    }
    let path = args.get("file_path").and_then(Value::as_str)?;
    let path = std::path::Path::new(path);
    let full = if path.is_absolute() || cwd.is_empty() {
        path.to_string_lossy().into_owned()
    } else {
        std::path::Path::new(cwd)
            .join(path)
            .to_string_lossy()
            .into_owned()
    };
    let line = if name == "read" {
        args.get("offset")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .filter(|n| *n >= 1)
            .unwrap_or(1)
    } else {
        1
    };
    Some((full, line))
}

/// File panel part 2: what an `edit` call changes — `old_string` and
/// `new_string` from its arguments, with `replace_all` (false when
/// missing). `None` for every other call and for an `edit` without both
/// strings.
fn tool_call_edit(name: &str, args: &Value) -> Option<FileEdit> {
    if name != "edit" {
        return None;
    }
    let old = args.get("old_string").and_then(Value::as_str)?;
    let new = args.get("new_string").and_then(Value::as_str)?;
    let all = args
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(FileEdit {
        old: old.to_string(),
        new: new.to_string(),
        all,
    })
}

/// The first top-level string value no longer than [`SHORT_VALUE_MAX`], for
/// tools this UI does not know a field layout for. The row already shows the
/// tool name, so this is the value alone; `""` means name only.
const SHORT_VALUE_MAX: usize = 60;
fn first_short_string(args: &Value) -> String {
    args.as_object()
        .map(|object| {
            object
                .values()
                .filter_map(Value::as_str)
                .find(|value| value.chars().count() <= SHORT_VALUE_MAX)
                .unwrap_or_default()
                .to_string()
        })
        .unwrap_or_default()
}

/// Step 7: output tokens per second, rounded to the nearest whole number.
/// A rate needs a real sample: under 20 tokens or under 200 ms it is `None`,
/// so a short blip never puts a noisy number in the status bar.
fn tok_rate(tokens: u64, elapsed: Duration) -> Option<u32> {
    if tokens < 20 {
        return None;
    }
    let ms = elapsed.as_millis() as u64;
    if ms < 200 {
        return None;
    }
    let per_mille = tokens.saturating_mul(1000);
    Some(((per_mille + ms / 2) / ms) as u32)
}

/// The session average rate: total output tokens over total time from first
/// delta to step end, across every finished step that produced a rate —
/// rounded like `tok_rate`. Under the sample floor (20 tokens, 200 ms) it is
/// `None`, so the average never shows before the first real step.
pub(crate) fn avg_rate(tokens: u64, ms: u64) -> Option<u32> {
    if tokens < 20 || ms < 200 {
        return None;
    }
    let per_mille = tokens.saturating_mul(1000);
    Some(((per_mille + ms / 2) / ms) as u32)
}

/// Status strip (STEP 3 of the task): the compact number format — below
/// 1000 the plain number, below a million whole thousands ("12K", "820K"),
/// above it millions rounded to one decimal with a trailing ".0" stripped
/// ("2.5M", "38.5M", "1M"). A missing value is the caller's dash, never
/// this function's: it always has a number to format.
pub fn short_number(n: u64) -> String {
    if n < 1000 {
        format!("{n}")
    } else if n < 1_000_000 {
        format!("{}K", n / 1000)
    } else {
        let tenths = (n + 50_000) / 100_000;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    }
}

/// Status strip (STEP 3): the CONTEXT cell's use of the context window —
/// the percent (0..=100, rounded by integer division) and whether it reads
/// amber, from 80 % up. `None` when no usage sample has arrived.
pub fn context_percent(context_tokens: Option<u64>, context_window: u64) -> Option<(u64, bool)> {
    let tokens = context_tokens?;
    let percent = tokens
        .saturating_mul(100)
        .checked_div(context_window)
        .unwrap_or(0);
    Some((percent, percent >= 80))
}

/// The 2026-12-24 task: the SPEED cell's third row in two parts — the
/// average and the cache share at the left, joined with " · " and carrying
/// only the parts that exist ("avg 180 · cache 97%"); the session's written
/// tokens at the right, in [`short_number`] ("1.1M written").
pub fn speed_detail(avg: Option<u32>, cache: Option<u8>, written: u64) -> (String, String) {
    let mut left: Vec<String> = Vec::new();
    if let Some(avg) = avg {
        left.push(format!("avg {avg}"));
    }
    if let Some(cache) = cache {
        left.push(format!("cache {cache}%"));
    }
    (left.join(" · "), format!("{} written", short_number(written)))
}

/// The 2026-12-24 task: the CONTEXT cell's muted line, after the label —
/// the tokens over the window and, when the engine's summarize point is
/// known, how many tokens remain until it: "46K of 131K · 61K until it
/// compacts". At or over the summarize point the line ends "· compacts
/// next". Without a usage sample the first figure is the dash.
pub fn context_use(tokens: Option<u64>, window: u64, compact_at: Option<u64>) -> String {
    let used = match tokens {
        Some(tokens) => short_number(tokens),
        None => "—".to_string(),
    };
    let tail = match (tokens, compact_at) {
        (Some(tokens), Some(compact_at)) if tokens >= compact_at => {
            " · compacts next".to_string()
        }
        (Some(tokens), Some(compact_at)) => {
            format!(" · {} until it compacts", short_number(compact_at - tokens))
        }
        _ => String::new(),
    };
    format!("{used} of {}{tail}", short_number(window))
}

/// The 2026-12-24 task: the SPEED cell's tooltip line — the read and the
/// cached total beside it: "1.5M read · 38.5M more came from the cache".
pub fn tokens_tooltip(read: u64, cached: u64) -> String {
    format!(
        "{} read · {} more came from the cache",
        short_number(read),
        short_number(cached)
    )
}

/// Window dock task STEP 4: the event time of an envelope's `time` field,
/// in epoch milliseconds. The wire carries it as a number of milliseconds
/// since the epoch (session_log.rs's `now_ms`); the app's fixtures carry
/// RFC 3339 strings. Both are accepted; anything else is `None`.
pub fn event_time_millis(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => {
            if let Ok(millis) = text.parse::<u64>() {
                return Some(millis);
            }
            iso8601_to_millis(text)
        }
        _ => None,
    }
}

/// Window dock task STEP 4: an RFC 3339 / ISO 8601 timestamp to epoch
/// milliseconds — "YYYY-MM-DDTHH:MM:SS", an optional `.fraction` and an
/// optional zone (`Z`, `+HH:MM`, `-HHMM`, `+HH`). A naive timestamp (no
/// zone) reads as UTC. The app has no date crate, so the conversion is
/// done here (the same way [`crate::clock`] does it in reverse).
pub fn iso8601_to_millis(text: &str) -> Option<u64> {
    // The date part.
    let mut sections = text.split(['T', 't', ' ']);
    let mut date = sections.next()?.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // The time part, split from the zone suffix.
    let rest = sections.next()?;
    if sections.next().is_some() {
        return None;
    }
    let (time, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    let mut clock = time.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second = clock.next()?;
    if clock.next().is_some() || hour > 23 || minute > 59 {
        return None;
    }
    let (second, fraction) = match second.split_once('.') {
        Some((second, fraction)) => (second, Some(fraction)),
        None => (second, None),
    };
    let second: i64 = second.parse().ok()?;
    if second > 59 {
        return None;
    }
    // The fraction, scaled to milliseconds (at most three digits count).
    let mut fraction_millis: u64 = 0;
    if let Some(fraction) = fraction {
        let take = fraction.len().min(3);
        let mut value: u64 = 0;
        for byte in fraction.as_bytes()[..take].iter() {
            if !byte.is_ascii_digit() {
                return None;
            }
            value = value * 10 + u64::from(byte - b'0');
        }
        for _ in take..3 {
            value *= 10;
        }
        fraction_millis = value;
    }
    // The zone's offset from UTC.
    let offset_millis: i64 = if zone.is_empty() || zone == "Z" || zone == "z" {
        0
    } else {
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let body = &zone[1..];
        let (oh, om) = match body.split_once(':') {
            Some((hour, minute)) => (hour, minute),
            None if body.len() == 4 => (&body[..2], &body[2..]),
            None if body.len() == 2 => (body, "00"),
            _ => return None,
        };
        let oh: i64 = oh.parse().ok()?;
        let om: i64 = om.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3_600_000 + om * 60_000)
    };
    // Days from the epoch to the civil date (Howard Hinnant's
    // `days_from_civil`), then the whole instant.
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let millis = days * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1_000
        + fraction_millis as i64
        - offset_millis;
    if millis < 0 {
        return None;
    }
    Some(millis as u64)
}

/// Window dock task STEP 4: one closed run of agent steps — 3 or more
/// consecutive Reasoning and ToolCall rows that no breaker splits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRun {
    /// The index of the run's first item.
    pub start: usize,
    /// How many items the run holds.
    pub len: usize,
    /// `read` calls in the run.
    pub reads: usize,
    /// `grep`/`glob` calls in the run.
    pub searches: usize,
    /// `bash` calls in the run.
    pub commands: usize,
    /// The worked time — "4m 12s": from the first item's event time to the
    /// last result's. `None` under 5 seconds, or when no event time is
    /// known.
    pub worked: Option<String>,
    /// The fold line's text: "Worked 4m 12s · read 9 files, 6 searches,
    /// 5 commands", zero parts left out.
    pub text: String,
}

/// Window dock task STEP 4: the tools that change files — their calls
/// break a run and stay visible.
const EDIT_TOOLS: [&str; 3] = ["edit", "write", "apply_patch"];

/// Window dock task STEP 4: whether one item may sit inside a grouped run.
/// Reasoning always may; a ToolCall may unless it failed or changes files
/// (`edit`, `write`, `apply_patch`). Every other kind — user messages,
/// assistant text, notices, approvals, file-change cards — breaks the run
/// and stays visible.
fn run_member(item: &Item) -> bool {
    match item.kind {
        ItemKind::Reasoning => true,
        ItemKind::ToolCall => match &item.tool {
            None => true,
            Some(tool) => {
                tool.status != ToolStatus::Error && !EDIT_TOOLS.contains(&tool.name.as_str())
            }
        },
        _ => false,
    }
}

/// Window dock task STEP 4: the session's grouped agent steps — runs of 3
/// or more consecutive Reasoning and ToolCall items. A run at the end of a
/// turn that is still running is not grouped: it may still grow.
pub fn agent_step_runs(items: &[Item], turn_active: bool) -> Vec<StepRun> {
    let mut runs = Vec::new();
    let mut index = 0;
    while index < items.len() {
        if !run_member(&items[index]) {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index + 1;
        while end < items.len() && run_member(&items[end]) {
            end += 1;
        }
        let len = end - start;
        if len >= 3 && !(turn_active && end == items.len()) {
            runs.push(build_step_run(items, start, len));
        }
        index = end;
    }
    runs
}

/// Window dock task STEP 4: one run's counts, worked time and fold text,
/// from the items at `start..start + len`. The time runs from the first
/// item's event time to the last one's — for a run ending in a tool result
/// that is the last result — and is left out under 5 seconds.
fn build_step_run(items: &[Item], start: usize, len: usize) -> StepRun {
    let mut reads = 0;
    let mut searches = 0;
    let mut commands = 0;
    let mut first: Option<u64> = None;
    let mut last: Option<u64> = None;
    for item in &items[start..start + len] {
        if let Some(tool) = &item.tool {
            match tool.name.as_str() {
                "read" => reads += 1,
                "grep" | "glob" => searches += 1,
                "bash" => commands += 1,
                _ => {}
            }
        }
        if let Some(time) = item.time {
            if first.is_none() {
                first = Some(time);
            }
            last = Some(time);
        }
    }
    let worked = match (first, last) {
        (Some(first), Some(last)) if last >= first && last - first >= 5_000 => {
            Some(run_duration_label(last - first))
        }
        _ => None,
    };
    let text = step_run_text(len, worked.as_deref(), reads, searches, commands);
    StepRun {
        start,
        len,
        reads,
        searches,
        commands,
        worked,
        text,
    }
}

/// Window dock task STEP 4: a run's worked time — "4m 12s" below an hour
/// (the seconds go out at whole minutes), "1h 5m" above, "12s" under a
/// minute.
pub(crate) fn run_duration_label(ms: u64) -> String {
    let total_seconds = ms / 1_000;
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 && seconds == 0 {
        format!("{minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// Window dock task STEP 4: the fold line's text — "Worked 4m 12s · read 9
/// files, 6 searches, 5 commands". Zero parts go out; the "Worked" prefix
/// only carries a time; a run with neither says its length.
pub fn step_run_text(
    len: usize,
    worked: Option<&str>,
    reads: usize,
    searches: usize,
    commands: usize,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if reads > 0 {
        parts.push(format!(
            "read {reads} {}",
            if reads == 1 { "file" } else { "files" }
        ));
    }
    if searches > 0 {
        parts.push(format!(
            "{searches} {}",
            if searches == 1 { "search" } else { "searches" }
        ));
    }
    if commands > 0 {
        parts.push(format!(
            "{commands} {}",
            if commands == 1 { "command" } else { "commands" }
        ));
    }
    match (worked, parts.is_empty()) {
        (Some(worked), false) => format!("Worked {worked} · {}", parts.join(", ")),
        (Some(worked), true) => format!("Worked {worked}"),
        (None, false) => parts.join(", "),
        (None, true) => format!("{len} steps"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(ty: &str, data: Value) -> Value {
        json!({ "type": ty, "seq": 1, "time": "2026-12-18T00:00:00Z", "data": data })
    }

    /// One feed item. Deltas are not `AppMsg`s — production code calls
    /// `apply_delta` directly; the test interleaves both kinds.
    enum Feed {
        Msg(AppMsg),
        Delta(u64, String, String),
    }

    fn feed(state: &mut ChatState, msgs: Vec<Feed>) {
        for msg in msgs {
            match msg {
                Feed::Delta(step, kind, text) => {
                    state.apply_delta(step, &kind, &text, Instant::now());
                }
                Feed::Msg(msg) => {
                    state.apply(msg);
                }
            }
        }
    }

    fn summarize(items: &[Item]) -> Vec<(ItemKind, String)> {
        items
            .iter()
            .map(|i| (i.kind, i.text.clone()))
            .collect()
    }

    /// A session with no conversation has nothing to compact; a user
    /// message, an assistant text, reasoning or a tool call makes it have
    /// messages. A notice alone is not a conversation.
    #[test]
    fn has_messages_tracks_the_conversation() {
        let mut st = ChatState::new("");
        assert!(!st.has_messages(), "a fresh state has no messages");
        // A notice alone is not a conversation.
        st.push_notice("Nothing to compact yet".to_string());
        assert!(!st.has_messages(), "a notice is not a message");
        // A user message is.
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "hi" }
            ] }),
        )));
        assert!(st.has_messages(), "a user message is a message");
    }

    /// "Go back" task: two turns folded from events, then an item inserted
    /// between them (a file-changes card lands mid-list); `turn_of_item`
    /// still answers 1 and 2.
    #[test]
    fn turn_of_item_survives_an_item_inserted_between_turns() {
        let mut st = ChatState::new("");
        feed(
            &mut st,
            vec![
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "user/message",
                    json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                        { "type": "text", "text": "one" }
                    ] }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 2 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "user/message",
                    json!({ "turn": 2, "step": 1, "source": { "kind": "user" }, "content": [
                        { "type": "text", "text": "two" }
                    ] }),
                ))),
            ],
        );
        let first = st
            .items
            .iter()
            .position(|i| i.kind == ItemKind::User)
            .unwrap();
        let second = st
            .items
            .iter()
            .rposition(|i| i.kind == ItemKind::User)
            .unwrap();
        // An item inserted between the two turns, like the file-changes
        // card piece 11 lands after its turn.
        st.items.insert(
            second,
            Item {
                kind: ItemKind::FileChanges,
                text: String::new(),
                tool: None,
                open: false,
                approval: None,
                changes: None,
                time: None,
            },
        );
        let second = st
            .items
            .iter()
            .rposition(|i| i.kind == ItemKind::User)
            .unwrap();
        assert_eq!(st.turn_of_item(first), Some(1));
        assert_eq!(st.turn_of_item(second), Some(2));
        // A row that is not a user bubble has no turn.
        assert_eq!(st.turn_of_item(first + 1), None);
    }

    /// push_notice appends one muted line and reports the appended change.
    #[test]
    fn push_notice_appends_one_muted_line() {
        let mut st = ChatState::new("");
        let ch = st.push_notice("Compacted: 92,300 → 21,400 tokens".to_string());
        assert_eq!(ch.appended, 1, "push_notice appends one item");
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].kind, ItemKind::Notice);
        assert_eq!(st.items[0].text, "Compacted: 92,300 → 21,400 tokens");
    }

    /// The same turn as the wire would send it, with and without deltas.
    fn turn_with_deltas() -> Vec<Feed> {
        vec![
            Feed::Msg(AppMsg::Status("running".into())),
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/start",
                json!({ "turn": 1, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "hi" }
                ] }),
            ))),
            Feed::Delta(1, "reasoning".into(), "Think".into()),
            Feed::Delta(1, "reasoning".into(), "ing...".into()),
            Feed::Delta(1, "text".into(), "Hello, ".into()),
            Feed::Delta(1, "text".into(), "world!".into()),
            Feed::Msg(AppMsg::Event(env(
                "assistant/message",
                json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                    { "type": "reasoning", "text": "Thinking..." },
                    { "type": "text", "text": "Hello, world!" }
                ] } }),
            ))),
            Feed::Msg(AppMsg::Event(env("step/end", json!({ "turn": 1, "step": 1 })))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ))),
            Feed::Msg(AppMsg::Status("idle".into())),
        ]
    }

    fn turn_without_deltas() -> Vec<Feed> {
        vec![
            Feed::Msg(AppMsg::Status("running".into())),
            Feed::Msg(AppMsg::Event(env(
                "turn/start",
                json!({ "turn": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "step/start",
                json!({ "turn": 1, "step": 1 }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                    { "type": "text", "text": "hi" }
                ] }),
            ))),
            Feed::Msg(AppMsg::Event(env(
                "assistant/message",
                json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                    { "type": "reasoning", "text": "Thinking..." },
                    { "type": "text", "text": "Hello, world!" }
                ] } }),
            ))),
            Feed::Msg(AppMsg::Event(env("step/end", json!({ "turn": 1, "step": 1 })))),
            Feed::Msg(AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": "completed" } }),
            ))),
            Feed::Msg(AppMsg::Status("idle".into())),
        ]
    }

    #[test]
    fn deltas_match_no_deltas() {
        let mut on = ChatState::new("");
        let mut off = ChatState::new("");
        feed(&mut on, turn_with_deltas());
        feed(&mut off, turn_without_deltas());
        assert_eq!(summarize(&on.items), summarize(&off.items));
        assert_eq!(on.items.len(), 3);
        assert_eq!(on.items[0].kind, ItemKind::User);
        assert_eq!(on.items[1].kind, ItemKind::Reasoning);
        assert_eq!(on.items[1].text, "Thinking...");
        assert_eq!(on.items[2].kind, ItemKind::AssistantText);
        assert_eq!(on.items[2].text, "Hello, world!");
        assert_eq!(on.status, Status::Idle);
    }

    /// Piece 10 step 4b: opening a sidebar row folds the stored log. The
    /// log arrives as complete events — no deltas — across several turns,
    /// tools included; the transcript must come out in wire order with each
    /// turn's items in place.
    #[test]
    fn old_log_folds_in_wire_order() {
        let mut st = ChatState::new("");
        feed(
            &mut st,
            vec![
                // Turn 1: a plain exchange.
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "step/start",
                    json!({ "turn": 1, "step": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "user/message",
                    json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                        { "type": "text", "text": "hi" }
                    ] }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "assistant/message",
                    json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                        { "type": "text", "text": "Hello!" }
                    ] } }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "step/end",
                    json!({ "turn": 1, "step": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "turn/end",
                    json!({ "turn": 1, "reason": { "kind": "completed" } }),
                ))),
                // Turn 2: a tool turn.
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 2 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "step/start",
                    json!({ "turn": 2, "step": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "user/message",
                    json!({ "turn": 2, "step": 1, "source": { "kind": "user" }, "content": [
                        { "type": "text", "text": "run ls" }
                    ] }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "tool/call",
                    json!({ "turn": 2, "step": 1, "callId": "c1", "name": "bash",
                            "arguments": { "command": "ls", "description": "list files" } }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "tool/result",
                    json!({ "turn": 2, "step": 1, "message": {
                        "role": "tool", "toolCallId": "c1", "isError": false,
                        "content": [ { "type": "text", "text": "PLAN.md" } ]
                    } }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "assistant/message",
                    json!({ "turn": 2, "step": 1, "message": { "role": "assistant", "content": [
                        { "type": "text", "text": "Done." }
                    ] } }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "step/end",
                    json!({ "turn": 2, "step": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "turn/end",
                    json!({ "turn": 2, "reason": { "kind": "completed" } }),
                ))),
            ],
        );
        let kinds: Vec<ItemKind> = st.items.iter().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            vec![
                ItemKind::User,          // hi
                ItemKind::AssistantText, // Hello!
                ItemKind::User,          // run ls
                ItemKind::ToolCall,      // bash ls
                ItemKind::AssistantText, // Done.
            ],
            "the log did not fold in wire order: {:?}",
            summarize(&st.items)
        );
        // The tool row carries the call and its result in one item.
        let tool = st.items[3].tool.as_ref().expect("the tool row");
        assert_eq!(tool.name, "bash");
        assert_eq!(tool.args, "list files");
        assert_eq!(tool.status, ToolStatus::Ok);
        // Text lands where the wire put it.
        assert_eq!(st.items[1].text, "Hello!");
        assert_eq!(st.items[4].text, "Done.");
    }

    /// File panel part 1: the row knows its file — a `read` call with a
    /// relative path and offset 40 gives the full path (joined to the
    /// session's folder) and 40; a `bash` call gives `None`.
    #[test]
    fn tool_call_file_joins_the_folder_and_keeps_the_offset() {
        let mut st = ChatState::new("/home/jk/work");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "read",
                    "arguments": { "file_path": "src/main.rs", "offset": 40 } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c2", "name": "bash",
                    "arguments": { "command": "ls" } }),
        )));
        let read = st.items[0].tool.as_ref().expect("the read row");
        assert_eq!(
            read.file,
            Some(("/home/jk/work/src/main.rs".to_string(), 40usize)),
            "a read with a relative path and offset gives the full path and 40"
        );
        let bash = st.items[1].tool.as_ref().expect("the bash row");
        assert_eq!(bash.file, None, "a bash call names no file");
    }

    #[test]
    fn reset_clears_partial_text() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        )));
        st.apply_delta(1, "text", "abc", Instant::now());
        let (ch, effect) = st.apply_delta(1, "reset", "", Instant::now());
        assert!(matches!(effect, DeltaEffect::Reset { .. }));
        assert_eq!(ch.cleared.len(), 1);
        assert_eq!(st.items[0].text, "");
        st.apply_delta(1, "text", "xyz", Instant::now());
        st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "text", "text": "xyz" }
            ] } }),
        )));
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].text, "xyz");
    }

    #[test]
    fn interrupt_mid_text_keeps_partial() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        )));
        st.apply_delta(1, "text", "part", Instant::now());
        // The server logs the interrupted reply with what was streamed.
        st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "interrupted": true, "message": {
                "role": "assistant",
                "content": [ { "type": "text", "text": "part" } ]
            } }),
        )));
        // The wire logs `session/interrupt` as an `aborted` turn/end
        // (session_log.rs `turn_end`), which now appends a muted "stopped"
        // row after the partial reply.
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "aborted" } }),
        )));
        st.apply(AppMsg::Status("idle".into()));
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.items[0].kind, ItemKind::AssistantText);
        assert_eq!(st.items[0].text, "part");
        assert_eq!(st.items[1].kind, ItemKind::Notice);
        assert_eq!(st.items[1].text, "stopped");
        assert_eq!(st.status, Status::Idle);
    }

    #[test]
    fn tool_result_status() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": { "command": "ls" } }),
        )));
        assert_eq!(st.items.len(), 1);
        let tool = st.items[0].tool.as_ref().unwrap();
        assert_eq!(tool.name, "bash");
        // A bash call with no `description` shows the name alone; the raw
        // arguments JSON is never rendered (dedicated coverage below).
        assert_eq!(tool.args, "");
        assert_eq!(tool.status, ToolStatus::Running);
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "c1", "isError": true,
                "content": [ { "type": "text", "text": "boom" } ]
            } }),
        )));
        assert_eq!(st.items[0].tool.as_ref().unwrap().status, ToolStatus::Error);

        // A successful call, matched by callId across steps.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 2, "callId": "c2", "name": "read",
                    "arguments": { "path": "PLAN.md" } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 2, "message": {
                "role": "tool", "toolCallId": "c2", "isError": false, "content": []
            } }),
        )));
        assert_eq!(st.items[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
    }

    #[test]
    fn bash_result_notes_for_exit_codes_and_signals() {
        let mut st = ChatState::new("");

        // exit 0: dsh renders no marker, the row stays a plain ✓.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "b0", "name": "bash",
                    "arguments": { "command": "true" } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "b0", "isError": false,
                "content": [ { "type": "text", "text": "(no output)" } ]
            } }),
        )));
        assert_eq!(st.items[0].tool.as_ref().unwrap().status, ToolStatus::Ok);
        assert_eq!(st.items[0].tool.as_ref().unwrap().result_note, None);

        // exit 1: dsh keeps a ran call out of isError and ends the text
        // with `[exit code: 1]`; the row reads the note.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "b1", "name": "bash",
                    "arguments": { "command": "false" } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "b1", "isError": false,
                "content": [ { "type": "text", "text": "boom\n[exit code: 1]" } ]
            } }),
        )));
        assert_eq!(st.items[1].tool.as_ref().unwrap().status, ToolStatus::Ok);
        assert_eq!(
            st.items[1].tool.as_ref().unwrap().result_note.as_deref(),
            Some("exit 1")
        );

        // killed: the signal marker reads as its note.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "b2", "name": "bash",
                    "arguments": { "command": "sleep 30" } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "b2", "isError": false,
                "content": [ { "type": "text", "text": "out\n[killed by signal: KILL]" } ]
            } }),
        )));
        assert_eq!(st.items[2].tool.as_ref().unwrap().status, ToolStatus::Ok);
        assert_eq!(
            st.items[2].tool.as_ref().unwrap().result_note.as_deref(),
            Some("killed by signal KILL")
        );

        // A non-bash tool never gets a note, marker-like text or not.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "r0", "name": "read",
                    "arguments": { "path": "PLAN.md" } }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "r0", "isError": false,
                "content": [ { "type": "text", "text": "[exit code: 1]" } ]
            } }),
        )));
        assert_eq!(st.items[3].tool.as_ref().unwrap().result_note, None);
    }

    #[test]
    fn tool_call_blocks_do_not_duplicate_tool_rows() {
        // assistant/message carries the tool-call blocks; the tool/call
        // event owns the row. Only one row may exist per call.
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "text", "text": "let me look" },
                { "type": "tool-call", "id": "c1", "name": "read", "arguments": {} }
            ] } }),
        )));
        assert_eq!(st.items.len(), 1);
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "read", "arguments": {} }),
        )));
        assert_eq!(st.items.len(), 2);
        assert_eq!(st.items[1].kind, ItemKind::ToolCall);
    }

    #[test]
    fn user_message_and_turn_error_notice() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "Read PLAN.md" }
            ] }),
        )));
        assert_eq!(st.items[0].kind, ItemKind::User);
        assert_eq!(st.items[0].text, "Read PLAN.md");
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "error" } }),
        )));
        assert_eq!(st.items[1].kind, ItemKind::Notice);
        assert!(st.items[1].text.contains("error"));
    }

    #[test]
    fn internal_user_kinds_never_become_bubbles() {
        // Fix 1 (Juan 2026-12-18): dsh marks injected context with
        // producer kinds on `source`; the window shows only kind "user".
        let mut st = ChatState::new("");
        for kind in [
            "agent-instructions",
            "runtime-context",
            "time-context",
            "user-approval",
        ] {
            st.apply(AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": kind }, "content": [
                    { "type": "text", "text": format!("internal {kind}") }
                ] }),
            )));
        }
        // A user message without a source field hides too.
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "content": [
                { "type": "text", "text": "no source" }
            ] }),
        )));
        assert!(st.items.is_empty(), "internal kinds leaked into items");
        // What the window typed still shows.
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "the real prompt" }
            ] }),
        )));
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].kind, ItemKind::User);
        assert_eq!(st.items[0].text, "the real prompt");
    }

    #[test]
    fn tool_arg_summaries() {
        // The wire sends `arguments` as a JSON *string*; each tool gets a
        // human one-liner, never raw JSON (Juan 2026-12-18).
        let cwd = "/home/jkzero/dsh-rs";
        let mut st = ChatState::new(cwd);
        let call = |id: &str, name: &str, arguments: &str| {
            AppMsg::Event(env(
                "tool/call",
                json!({ "turn": 1, "step": 1, "callId": id, "name": name,
                        "arguments": arguments }),
            ))
        };
        // bash shows its description.
        st.apply(call("a", "bash", "{\"command\":\"ls\",\"description\":\"list files\"}"));
        assert_eq!(st.items[0].tool.as_ref().unwrap().args, "list files");
        // read/edit/write show file_path relative to the session folder.
        st.apply(call(
            "b",
            "read",
            "{\"file_path\":\"/home/jkzero/dsh-rs/app/src/main.rs\"}",
        ));
        assert_eq!(st.items[1].tool.as_ref().unwrap().args, "app/src/main.rs");
        // A path outside the folder stays as given.
        st.apply(call("c", "write", "{\"file_path\":\"/etc/hosts\"}"));
        assert_eq!(st.items[2].tool.as_ref().unwrap().args, "/etc/hosts");
        // grep/glob show the pattern and the path.
        st.apply(call(
            "d",
            "grep",
            "{\"pattern\":\"fn main\",\"path\":\"src\"}",
        ));
        assert_eq!(st.items[3].tool.as_ref().unwrap().args, "fn main in src");
        // An unknown tool shows the first short string value; a long value is
        // skipped regardless of key order.
        st.apply(call(
            "e",
            "frobnicate",
            "{\"zz\":\"a value far longer than the sixty character limit so it is skipped over\",\"ab\":\"target.rs\"}",
        ));
        assert_eq!(st.items[4].tool.as_ref().unwrap().args, "target.rs");
        // Unparseable arguments show the name alone.
        st.apply(call("f", "bash", "{not json"));
        assert_eq!(st.items[5].tool.as_ref().unwrap().args, "");
        assert_eq!(st.items[5].tool.as_ref().unwrap().name, "bash");
    }

    #[test]
    fn turn_end_reason_lines() {
        // Each non-completed turn/end appends one muted row (Juan 2026-12-18).
        let mut st = ChatState::new("");
        let end = |kind: &str| {
            AppMsg::Event(env(
                "turn/end",
                json!({ "turn": 1, "reason": { "kind": kind } }),
            ))
        };
        // completed shows nothing: the finished reply is visible.
        st.apply(end("completed"));
        assert_eq!(st.items.len(), 0);
        st.apply(end("aborted"));
        assert_eq!(st.items[0].kind, ItemKind::Notice);
        assert_eq!(st.items[0].text, "stopped");
        st.apply(end("max-tokens"));
        assert_eq!(
            st.items[1].text,
            "The reply was cut at its token limit. Write \"continue\" to go on."
        );
        st.apply(end("step-limit"));
        assert_eq!(
            st.items[2].text,
            "Stopped at the step limit. Write \"continue\" to go on."
        );
        // error carries its message.
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "error",
                "error": { "message": "boom", "code": "UNKNOWN" } } }),
        )));
        assert_eq!(st.items[3].text, "error: boom");
    }

    #[test]
    fn compaction_status_bracket() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Status("running".into()));
        st.apply(AppMsg::Event(env("compaction/start", json!({ "turn": 1 }))));
        assert_eq!(st.status, Status::Compacting);
        st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
        // The turn is still active: back to running, not idle.
        assert_eq!(st.status, Status::Running);
        st.apply(AppMsg::Status("idle".into()));
        assert_eq!(st.status, Status::Idle);
    }

    /// Sidebar task step 4 (Juan's screenshot): a session opened from the
    /// sidebar folds its log — events only, no wire `status` messages — and
    /// a finished session showed "running" in the footer. The cause: a
    /// compaction inside the turn sets Running at `compaction/end` (the
    /// turn is active), and `turn/end` closed the turn but never closed the
    /// status. A log with a compaction and a completed turn must leave the
    /// session idle.
    #[test]
    fn a_folded_log_with_compaction_and_a_closed_turn_is_idle() {
        let mut st = ChatState::new("");
        feed(
            &mut st,
            vec![
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "user/message",
                    json!({ "turn": 1, "step": 1, "source": { "kind": "user" },
                        "content": [ { "type": "text", "text": "hi" } ] }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "compaction/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "compaction/end",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "turn/end",
                    json!({ "turn": 1, "reason": { "kind": "completed" } }),
                ))),
            ],
        );
        assert_eq!(
            st.status,
            Status::Idle,
            "a loaded session with a closed turn is idle, not running"
        );
        assert!(!st.turn_active);
    }

    /// The same log without the compaction: a completed turn was already
    /// idle (nothing set Running), and stays idle — the fix changes no
    /// other outcome.
    #[test]
    fn a_folded_completed_turn_without_compaction_is_idle() {
        let mut st = ChatState::new("");
        feed(
            &mut st,
            vec![
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "turn/end",
                    json!({ "turn": 1, "reason": { "kind": "completed" } }),
                ))),
            ],
        );
        assert_eq!(st.status, Status::Idle);
    }

    /// A turn left open in a folded log stays running: the session really
    /// is mid-turn (the window was closed on it), so the footer says
    /// "running" until a `turn/end` arrives.
    #[test]
    fn a_folded_log_with_an_open_turn_is_running() {
        let mut st = ChatState::new("");
        feed(
            &mut st,
            vec![
                Feed::Msg(AppMsg::Event(env(
                    "turn/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "compaction/start",
                    json!({ "turn": 1 }),
                ))),
                Feed::Msg(AppMsg::Event(env(
                    "compaction/end",
                    json!({ "turn": 1 }),
                ))),
            ],
        );
        assert_eq!(st.status, Status::Running);
        assert!(st.turn_active);
    }

    #[test]
    fn died_sets_error_and_idle() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Status("running".into()));
        st.apply(AppMsg::Died {
            reason: "the server closed the connection".into(),
        });
        assert!(st.error.is_some());
        assert_eq!(st.status, Status::Idle);
    }

    #[test]
    fn changes_track_appends_and_finalization() {
        let mut st = ChatState::new("");
        let (ch, effect) = st.apply_delta(1, "text", "a", Instant::now());
        assert_eq!(ch.appended, 1);
        assert!(matches!(effect, DeltaEffect::Text { created: true, .. }));
        let (ch, effect) = st.apply_delta(1, "text", "b", Instant::now());
        assert_eq!(ch.appended, 0);
        assert!(matches!(effect, DeltaEffect::Text { created: false, .. }));
        // Finalization replaces the partial in place: no new item.
        let ch2 = st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant",
                "content": [ { "type": "text", "text": "ab" } ] } }),
        )));
        assert_eq!(ch2.appended, 0);
        assert_eq!(ch2.finalized, vec![0]);
        assert_eq!(st.items[0].text, "ab");
    }

    // ------------------------------------------------------------------
    // Approval cards (piece 10 step 3)
    // ------------------------------------------------------------------

    fn approval_request(id: i64) -> AppMsg {
        AppMsg::ApprovalRequest {
            id,
            params: json!({
                "sessionId": "s1",
                "toolName": "write",
                "callId": "call-write",
                "reason": "escalate sandbox to danger-full-access: the test needs a file",
                "target": "/tmp/outside.txt",
                "mode": "danger-full-access",
                "justification": "the test needs a file outside the workspace",
                "rule": "defer.escalation-outside-home",
                "cwd": "/home/jk/work",
            }),
        }
    }

    /// An `approval/request` for an arbitrary tool, carrying the call's
    /// arguments the way the server sends them since piece 10 step 3.
    fn approval_request_args(id: i64, tool: &str, arguments: Value) -> AppMsg {
        AppMsg::ApprovalRequest {
            id,
            params: json!({
                "sessionId": "s1",
                "toolName": tool,
                "callId": format!("call-{id}"),
                "reason": "escalate sandbox to danger-full-access: the test needs a file",
                "target": "/tmp/outside.txt",
                "mode": "danger-full-access",
                "justification": "the test needs a file outside the workspace",
                "rule": "defer.sensitive-path",
                "cwd": "/home/jk/work",
                "arguments": arguments,
            }),
        }
    }

    fn approval_of(st: &ChatState, idx: usize) -> &ApprovalInfo {
        st.items[idx]
            .approval
            .as_ref()
            .expect("approval card")
    }

    #[test]
    fn approval_request_builds_a_pending_card_and_allow_answers_it() {
        let mut st = ChatState::new("/home/jk/work");
        let ch = st.apply(approval_request(7));
        assert_eq!(ch.appended, 1);
        assert!(ch.approval_shown);
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].kind, ItemKind::Approval);
        let card = approval_of(&st, 0);
        assert_eq!(card.request_id, 7);
        assert_eq!(card.tool, "write");
        assert_eq!(card.target, "/tmp/outside.txt");
        assert_eq!(card.access, "outside the sandbox");
        assert_eq!(
            card.justification,
            "the test needs a file outside the workspace"
        );
        assert_eq!(card.rule, "defer.escalation-outside-home");
        assert_eq!(card.folder, "/home/jk/work");
        assert_eq!(card.status, ApprovalStatus::Pending);
        assert!(st.waiting_for_approval());

        // The answer moves the card out of Pending; a second answer does
        // nothing (the UI also guards, and the client guards on the wire).
        assert!(st.answer_approval(7, true));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
        assert!(!st.answer_approval(7, false));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
        assert!(!st.waiting_for_approval());
    }

    #[test]
    fn deny_answers_the_card_as_denied() {
        let mut st = ChatState::new("");
        st.apply(approval_request(7));
        assert!(st.answer_approval(7, false));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Denied);
        assert!(!st.waiting_for_approval());
    }

    /// The turn grant ("Allow for this task"): the card may offer the third
    /// button only when the request carries `canGrantTurn: true`. An old
    /// server sends no such field, and a card without it keeps two buttons.
    #[test]
    fn the_card_offers_the_turn_grant_only_when_the_request_says_so() {
        let mut st = ChatState::new("");
        st.apply(approval_request(7));
        assert!(
            !approval_of(&st, 0).can_grant_turn,
            "a request without the field gets no grant button"
        );
        let mut st = ChatState::new("");
        st.apply(AppMsg::ApprovalRequest {
            id: 7,
            params: json!({
                "sessionId": "s1",
                "toolName": "bash",
                "callId": "call-1",
                "reason": "escalate sandbox to danger-full-access: the target is an unresolved variable",
                "target": "ls $GRANT_VAR",
                "mode": "danger-full-access",
                "justification": "the test needs the listing",
                "rule": "defer.escalation-target-unknown",
                "cwd": "/home/jk/work",
                "canGrantTurn": true,
            }),
        });
        assert!(
            approval_of(&st, 0).can_grant_turn,
            "a request with canGrantTurn gets the grant button"
        );
    }

    /// The turn grant's counter: one `approval/decided` with decidedBy
    /// `turn-grant` per covered call; the user's own decisions — the answer
    /// that created the grant, a rejection — do not count. `turn/end` drops
    /// the grant and the count with it, the way the engine drops the grant.
    #[test]
    fn the_turn_grant_counter_follows_covered_calls_and_dies_with_the_turn() {
        let mut st = ChatState::new("");
        st.turn_grant_active = true;
        st.turn_grant_commands = 0;
        st.apply(AppMsg::Event(env(
            "approval/decided",
            json!({ "id": 1, "toolName": "bash", "callId": "call-1", "outcome": "allowed-once", "decidedBy": "turn-grant" }),
        )));
        st.apply(AppMsg::Event(env(
            "approval/decided",
            json!({ "id": 2, "toolName": "bash", "callId": "call-2", "outcome": "allowed-once", "decidedBy": "turn-grant" }),
        )));
        // The creating answer and any other decision are the user's: no count.
        st.apply(AppMsg::Event(env(
            "approval/decided",
            json!({ "id": 0, "toolName": "bash", "callId": "call-0", "outcome": "allowed-once", "decidedBy": "user" }),
        )));
        assert_eq!(st.turn_grant_commands, 2, "only covered calls count");
        // The turn ends: the engine drops the grant, and the line goes too.
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        )));
        assert!(!st.turn_grant_active, "turn/end drops the grant");
        assert_eq!(st.turn_grant_commands, 0, "turn/end drops the count");
    }

    #[test]
    fn two_consecutive_requests_make_two_cards() {
        let mut st = ChatState::new("");
        let ch1 = st.apply(approval_request(7));
        let ch2 = st.apply(approval_request(8));
        assert_eq!(ch1.appended, 1);
        assert_eq!(ch2.appended, 1);
        assert_eq!(st.items.len(), 2);
        assert!(st.waiting_for_approval());
        // Answering the first leaves the second pending.
        assert!(st.answer_approval(7, true));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Allowed);
        assert_eq!(approval_of(&st, 1).status, ApprovalStatus::Pending);
        assert!(st.waiting_for_approval());
        // A duplicated request frame for a known id changes nothing.
        let ch3 = st.apply(approval_request(7));
        assert_eq!(ch3.appended, 0);
        assert!(!ch3.approval_shown);
        assert_eq!(st.items.len(), 2);
    }

    #[test]
    fn approval_card_details_come_from_the_arguments() {
        // edit: the old and the new text, in that order.
        let mut st = ChatState::new("");
        st.apply(approval_request_args(
            7,
            "edit",
            json!({
                "file_path": "/home/jk/work/notes.txt",
                "old_string": "first line\nsecond line",
                "new_string": "first line\nsecond line, changed",
            }),
        ));
        let card = approval_of(&st, 0);
        let labels: Vec<&str> = card.details.iter().map(|d| d.label.as_str()).collect();
        assert_eq!(labels, ["Old text", "New text"]);
        assert_eq!(card.details[0].text, "first line\nsecond line");
        assert_eq!(card.details[1].text, "first line\nsecond line, changed");

        // write: the content.
        let mut st = ChatState::new("");
        st.apply(approval_request_args(
            7,
            "write",
            json!({"file_path": "/tmp/outside.txt", "content": "TEST=1"}),
        ));
        let card = approval_of(&st, 0);
        assert_eq!(card.details.len(), 1);
        assert_eq!(card.details[0].label, "Content");
        assert_eq!(card.details[0].text, "TEST=1");

        // Control characters in the arguments are escaped like the target:
        // they can never move the cursor or hide text on the card.
        let mut st = ChatState::new("");
        st.apply(approval_request_args(
            7,
            "write",
            json!({"content": "secret\u{1b}[31m"}),
        ));
        assert_eq!(approval_of(&st, 0).details[0].text, "secret\\x1b[31m");

        // bash: no details — the command already rides the target.
        let mut st = ChatState::new("");
        st.apply(approval_request_args(
            7,
            "bash",
            json!({"command": "cat /tmp/outside.txt"}),
        ));
        assert!(approval_of(&st, 0).details.is_empty());

        // A request without arguments (a server from before this piece)
        // makes no details.
        let mut st = ChatState::new("");
        st.apply(approval_request(7));
        assert!(approval_of(&st, 0).details.is_empty());
    }

    #[test]
    fn approval_card_details_cap_at_eight_lines() {
        // Twelve lines: the first eight, then the dropped-count tail.
        let content = (1..=12)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut st = ChatState::new("");
        st.apply(approval_request_args(7, "write", json!({"content": content})));
        let expected = (1..=8)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            approval_of(&st, 0).details[0].text,
            format!("{expected}\n… 4 more lines")
        );

        // Exactly eight lines: no tail.
        let content = (1..=8)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut st = ChatState::new("");
        st.apply(approval_request_args(8, "write", json!({"content": content})));
        assert_eq!(approval_of(&st, 0).details[0].text, content);
    }

    #[test]
    fn every_defer_rule_in_dsh_guard_has_a_sentence() {
        // The rules the judge can return, straight from dsh-guard's source:
        // every "defer...." string literal in the crate. A rule added there
        // without a sentence here fails this test.
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/dsh-guard/src");
        fn collect(dir: &std::path::Path, rules: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, rules);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    // Pull out every "defer...." literal, in order.
                    let mut rest = text.as_str();
                    while let Some(start) = rest.find("\"defer.") {
                        rest = &rest[start + 1..];
                        let Some(end) = rest.find('"') else { break };
                        let rule = &rest[..end];
                        if !rules.iter().any(|r| r == rule) {
                            rules.push(rule.to_string());
                        }
                        rest = &rest[end..];
                    }
                }
            }
        }
        let mut rules = Vec::new();
        collect(&src, &mut rules);
        assert!(
            !rules.is_empty(),
            "no defer rules found under {}",
            src.display()
        );
        for rule in &rules {
            assert!(
                defer_sentence(rule).is_some(),
                "dsh-guard rule {rule} has no sentence"
            );
        }
        // A rule this client does not know has no sentence: the card shows
        // its raw name instead.
        assert!(defer_sentence("defer.made-up").is_none());
    }

    #[test]
    fn end_of_turn_cancels_a_pending_card() {
        let mut st = ChatState::new("");
        st.apply(approval_request(7));
        assert!(st.waiting_for_approval());
        // An interrupt ends the turn as `aborted` (session_log.rs).
        let ch = st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "aborted" } }),
        )));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
        assert!(!st.waiting_for_approval());
        assert!(ch.approvals_changed.contains(&0));
        // A cancelled card can no longer be answered.
        assert!(!st.answer_approval(7, true));
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
    }

    #[test]
    fn server_death_cancels_a_pending_card() {
        let mut st = ChatState::new("");
        st.apply(approval_request(7));
        let ch = st.apply(AppMsg::Died {
            reason: "the server closed the connection".into(),
        });
        assert_eq!(approval_of(&st, 0).status, ApprovalStatus::Cancelled);
        assert!(!st.waiting_for_approval());
        assert!(ch.approvals_changed.contains(&0));
    }

    #[test]
    fn the_card_target_is_escaped_on_the_way_in() {
        let mut st = ChatState::new("");
        // A target that tries to hide text: an escape sequence, a carriage
        // return, and a right-to-left override.
        let msg = AppMsg::ApprovalRequest {
            id: 7,
            params: json!({
                "toolName": "bash",
                "target": "echo hi\u{1b}[31m\rcat /etc/passwd\u{202e}evil",
                "mode": "danger-full-access",
            }),
        };
        st.apply(msg);
        let card = approval_of(&st, 0);
        assert_eq!(
            card.target,
            "echo hi\\x1b[31m\\x0dcat /etc/passwd\\u{202e}evil"
        );
    }

    #[test]
    fn escape_display_keeps_newlines_and_escapes_everything_else() {
        assert_eq!(escape_display("a\nb"), "a\nb");
        assert_eq!(escape_display("\t"), "\\x09");
        assert_eq!(escape_display("\u{7f}"), "\\x7f");
        assert_eq!(escape_display("\u{200f}"), "\\u{200f}");
        assert_eq!(escape_display("\u{2066}x\u{2069}"), "\\u{2066}x\\u{2069}");
        assert_eq!(escape_display("plain text"), "plain text");
    }

    // ---- Piece 10 step 7: the status bar's state ----

    fn assistant_message_with_usage(usage: Value) -> AppMsg {
        AppMsg::Event(env(
            "assistant/message",
            json!({
                "turn": 1,
                "step": 1,
                "message": { "role": "assistant", "content": [
                    { "type": "text", "text": "hi" }
                ] },
                "usage": usage
            }),
        ))
    }

    #[test]
    fn usage_fills_context_and_cache() {
        let mut st = ChatState::new("");
        st.apply(assistant_message_with_usage(json!({
            "inputTokens": 100,
            "cacheReadTokens": 300,
            "outputTokens": 50
        })));
        // context = input + cache-read + output = 100 + 300 + 50 = 450.
        assert_eq!(st.context_tokens, Some(450));
        // cache = cache-read / (input + cache-read) = 300 / 400 = 75 %.
        assert_eq!(st.cache_percent, Some(75));
    }

    #[test]
    fn a_message_without_usage_keeps_them() {
        let mut st = ChatState::new("");
        st.context_tokens = Some(450);
        st.cache_percent = Some(75);
        st.tok_per_s = Some(180);
        // Same message with the `usage` object left out entirely.
        st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({
                "turn": 1,
                "step": 1,
                "message": { "role": "assistant", "content": [
                    { "type": "text", "text": "hi" }
                ] }
            }),
        )));
        assert_eq!(st.context_tokens, Some(450));
        assert_eq!(st.cache_percent, Some(75));
        assert_eq!(st.tok_per_s, Some(180));
    }

    #[test]
    fn step_and_last_turn_failed_follow_the_events() {
        let mut st = ChatState::new("");
        // A fresh turn restarts the step counter and clears the failure flag.
        st.step = 9;
        st.last_turn_failed = true;
        st.apply(AppMsg::Event(env("turn/start", json!({ "turn": 2 }))));
        assert_eq!(st.step, 0);
        assert!(!st.last_turn_failed);
        // step/start moves the counter.
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 2, "step": 3 }),
        )));
        assert_eq!(st.step, 3);
        // An `error` reason failed the turn.
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 2, "reason": { "kind": "error" } }),
        )));
        assert!(st.last_turn_failed);
        // A new turn clears the failure again.
        st.apply(AppMsg::Event(env("turn/start", json!({ "turn": 3 }))));
        assert!(!st.last_turn_failed);
        // A completed turn ends with no failure.
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 3, "reason": { "kind": "completed" } }),
        )));
        assert!(!st.last_turn_failed);
    }

    #[test]
    fn tok_rate_limits() {
        use std::time::Duration;
        // Under 20 tokens: no rate, however long it ran.
        assert_eq!(tok_rate(19, Duration::from_secs(10)), None);
        // Under 200 ms: no rate, however many tokens.
        assert_eq!(tok_rate(500, Duration::from_millis(199)), None);
        // A real sample: 200 tokens in 1000 ms = 200 tok/s.
        assert_eq!(tok_rate(200, Duration::from_millis(1000)), Some(200));
        // Rounded to the nearest whole number: 100 tokens in 300 ms ≈ 333.
        assert_eq!(tok_rate(100, Duration::from_millis(300)), Some(333));
    }

    /// The session average over a known sequence of finished steps: total
    /// output tokens over total time from first delta to step end.
    #[test]
    fn avg_rate_over_known_steps() {
        // One step: 226 tokens in 1000 ms = 226 tok/s, average included.
        assert_eq!(avg_rate(226, 1000), Some(226));
        // Three steps — (500 tok, 2000 ms), (300 tok, 1000 ms), (100 tok,
        // 500 ms): 900 tokens over 3500 ms ≈ 257 tok/s.
        assert_eq!(avg_rate(900, 3500), Some(257));
        // The sample floor holds for the totals too: no average before the
        // first real step.
        assert_eq!(avg_rate(0, 0), None);
        assert_eq!(avg_rate(19, 5000), None);
        assert_eq!(avg_rate(500, 199), None);
    }

    /// `note_rate` folds each finished step into the footer's rate and the
    /// session average; a step under the sample floor joins neither.
    #[test]
    fn note_rate_folds_steps_into_the_average() {
        use std::time::Duration;
        let mut st = ChatState::new("");
        // Step 1: 500 tokens in 2000 ms = 250 tok/s; the average equals it
        // with a single step.
        st.note_rate(500, Duration::from_millis(2000));
        assert_eq!(st.tok_per_s, Some(250));
        assert_eq!(st.avg_tok_per_s(), Some(250));
        // Step 2: the footer's rate is the last step's; the average covers
        // both — 800 tokens over 3000 ms ≈ 267 tok/s.
        st.note_rate(300, Duration::from_millis(1000));
        assert_eq!(st.tok_per_s, Some(300));
        assert_eq!(st.avg_tok_per_s(), Some(267));
        // A blip under the floor joins neither total, and does not replace
        // the last step's rate.
        st.note_rate(10, Duration::from_millis(5000));
        assert_eq!(st.tok_per_s, Some(300));
        assert_eq!(st.rate_tokens, 800);
        assert_eq!(st.avg_tok_per_s(), Some(267));
    }

    /// The speed folds through the real event path: a step's first delta
    /// marks the output start, its assistant/message folds the usage. The
    /// average rebuilds from folded events, so a session opened from the
    /// sidebar — whose log folds through the same events — gets it too.
    #[test]
    fn speed_folds_through_delta_and_message() {
        use std::time::Duration;
        let mut st = ChatState::new("");
        // A fast sample is under the 200 ms floor: no rate, nothing folded —
        // as in a replayed log, whose events carry no deltas.
        st.apply_delta(1, "text", "hello", Instant::now());
        st.apply(assistant_message_with_usage(json!({ "outputTokens": 100 })));
        assert_eq!(st.tok_per_s, None);
        assert_eq!(st.avg_tok_per_s(), None);
        assert_eq!(st.rate_tokens, 0);
        // Two finished steps with real elapsed time: each step/start clears
        // the mark, each delta sets it, each message folds the sample.
        for (step, tokens) in [(2u64, 100u64), (3, 400)] {
            st.apply(AppMsg::Event(env(
                "step/start",
                json!({ "turn": 1, "step": step }),
            )));
            st.apply_delta(step, "text", "x", Instant::now());
            std::thread::sleep(Duration::from_millis(220));
            st.apply(assistant_message_with_usage(json!({ "outputTokens": tokens })));
        }
        // Both steps folded their output into the totals; the strip's speed
        // cell shows the last step's rate with the average beside it. Loose
        // bounds keep the test off the scheduler's shoulder — the exact
        // values are the known-sequence tests' job.
        assert_eq!(st.rate_tokens, 500);
        let last = st.tok_per_s.expect("a rate after real samples");
        let avg = st.avg_tok_per_s().expect("an average after real samples");
        assert!((100..100_000).contains(&last), "last rate {last}");
        assert!((100..100_000).contains(&avg), "average {avg}");
        // The left detail part carries the average and the cache share, in
        // the strip's format; the right one the written tokens.
        let (left, right) = speed_detail(st.tok_per_s, st.cache_percent, st.tokens_written);
        assert!(left.contains("avg "), "detail left: {left}");
        assert!(right.contains("written"), "detail right: {right}");
    }

    /// The 2026-12-26 task: the live rate — invented deltas at invented
    /// times, no sleeping. A finished step teaches the ratio (2000 output
    /// tokens over 10000 characters: 0.2 per character); a steady stream
    /// of 1000 characters a second then reads 200 tok/s over the window's
    /// real length.
    #[test]
    fn live_rate_reads_a_steady_stream_at_the_learned_ratio() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut st = ChatState::new("");

        // The finished step: 10000 characters streamed, 2000 output tokens.
        st.apply_delta(1, "text", &"a".repeat(10_000), at(0));
        st.note_rate(2000, Duration::from_secs(4));
        assert_eq!(st.finished_chars, 10_000);
        assert!((st.tokens_per_char() - 0.2).abs() < 1e-6);
        // The step ends: its window leaves the live rate's window. (The
        // event's own sample is under tok_rate's floor — the ratio above
        // is the direct `note_rate`'s.)
        st.apply(assistant_message_with_usage(json!({ "outputTokens": 2000 })));

        // A steady stream: 100 characters every 100 ms — 1000 characters
        // a second. At the learned ratio the rate is 200 tok/s.
        for i in 0..10u64 {
            st.apply_delta(2, "text", &"b".repeat(100), at(i * 100));
        }
        let rate = st.live_rate(at(1000)).expect("a rate mid-stream");
        assert!((rate - 200.0).abs() < 0.5, "steady rate {rate}");
    }

    /// The 2026-12-26 task: the live rate's edges — no estimate before
    /// 200 ms of deltas, none when the last delta is older than 600 ms,
    /// and a reset, the step's end and the turn's end clear the window.
    #[test]
    fn live_rate_pauses_resets_and_ends_carry_none() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut st = ChatState::new("");

        // Two deltas 150 ms apart, read 190 ms after the first: the
        // window is 190 ms long — under the 200 ms floor, no estimate.
        st.apply_delta(1, "text", &"a".repeat(100), at(0));
        st.apply_delta(1, "text", &"a".repeat(100), at(150));
        assert_eq!(st.live_rate(at(190)), None);

        // A third delta pushes the window past the floor: a rate appears.
        st.apply_delta(1, "text", &"a".repeat(100), at(300));
        assert!(st.live_rate(at(350)).is_some());

        // The stream pauses: the last delta older than 600 ms — none.
        assert_eq!(st.live_rate(at(950)), None);

        // A reset clears the window: none until new deltas come.
        st.apply_delta(1, "reset", "", at(1000));
        assert_eq!(st.live_rate(at(1050)), None);

        // The step's end clears it too.
        st.apply_delta(1, "text", &"a".repeat(100), at(1100));
        st.apply_delta(1, "text", &"a".repeat(100), at(1250));
        st.apply_delta(1, "text", &"a".repeat(100), at(1400));
        assert!(st.live_rate(at(1450)).is_some());
        st.apply(assistant_message_with_usage(json!({ "outputTokens": 30 })));
        assert_eq!(st.live_rate(at(1500)), None);

        // And so does the turn's end.
        st.apply_delta(1, "text", &"a".repeat(100), at(1600));
        st.apply_delta(1, "text", &"a".repeat(100), at(1750));
        st.apply_delta(1, "text", &"a".repeat(100), at(1900));
        assert!(st.live_rate(at(1950)).is_some());
        st.apply(AppMsg::Event(env(
            "turn/end",
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        )));
        assert_eq!(st.live_rate(at(2000)), None);
    }

    /// The 2026-12-26 task: the ratio — 0.28 tokens per character until a
    /// step has finished, the session's finished characters' real figure
    /// after one.
    #[test]
    fn live_rate_ratio_learns_from_a_finished_step() {
        let t0 = Instant::now();
        let mut st = ChatState::new("");
        // No finished step yet: the rough figure.
        st.apply_delta(1, "text", &"a".repeat(500), t0);
        assert!((st.tokens_per_char() - 0.28).abs() < 1e-6);
        // The step finishes: 1000 output tokens over 500 characters — 2.0.
        st.note_rate(1000, Duration::from_secs(2));
        assert_eq!(st.finished_chars, 500);
        assert!((st.tokens_per_char() - 2.0).abs() < 1e-6);
    }

    /// The 2026-12-26 task: the gauge across a tool call. A session at a
    /// steady 200 tok/s and 0.28 tokens per character — 65 characters every
    /// 100 ms is 715 characters a second, which at 0.28 is 200.2 — runs one
    /// text step, one step of mostly arguments, then another text step. The
    /// arguments count like any other kind: mid-stream the live rate stays
    /// within 10% of 200 in all three steps, and never goes None while the
    /// arguments stream. The tool rows come from `tool/call` events, so the
    /// arguments deltas add no row either. Steps 1 and 2 finish with their
    /// real tokens through note_rate — over the floor — so the ratio is
    /// learned and lands within 10% of 0.28.
    #[test]
    fn live_rate_holds_across_a_tool_call() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut st = ChatState::new("");
        // No step has finished with a rate yet: the rough figure, 0.28.
        assert!((st.tokens_per_char() - 0.28).abs() < 1e-6);

        let within_10_percent = |rate: f32| {
            assert!(
                (180.0..220.0).contains(&rate),
                "the live rate {rate} strays from 200 by more than 10%"
            );
        };

        // Step 1, text: 12 deltas of 65 characters, one every 100 ms. The
        // read at the last delta's time sees the 11 entries of the last
        // second — 715 characters over 1000 ms.
        for i in 0..12u64 {
            st.apply_delta(1, "text", &"a".repeat(65), at(i * 100));
        }
        within_10_percent(st.live_rate(at(1100)).expect("a rate mid-stream"));
        // The step ends with its real tokens through note_rate: 780
        // characters at the true 0.28 tokens per character are 218 tokens —
        // over the floor — so the session learns the ratio (218 / 780). The
        // elapsed is the step's own span, its first delta to its last.
        st.note_rate(218, Duration::from_millis(1100));

        // Step 2, mostly arguments: the tool name, then 13 pieces of 65
        // characters. The reads land mid-arguments: once the stream has 200
        // ms of history the rate holds and is never None.
        st.apply_delta(2, "tool", "read", at(1200));
        let rows_before = st.items.len();
        for i in 0..13u64 {
            st.apply_delta(2, "tool-args", &"j".repeat(65), at(1300 + i * 100));
            if i >= 1 {
                let rate = st
                    .live_rate(at(1300 + i * 100))
                    .expect("a rate while the arguments stream");
                within_10_percent(rate);
            }
        }
        // The arguments deltas changed no row and no text.
        assert_eq!(st.items.len(), rows_before, "the arguments deltas add no row");
        // The step ends with its real tokens: 849 characters — the tool
        // name plus the arguments — at 0.28 are 238 tokens, over the floor,
        // so the ratio keeps learning.
        st.note_rate(238, Duration::from_millis(1300));

        // Step 3, text again: 11 deltas, the read at the last delta's time
        // sees the same steady window as step 1's.
        for i in 0..11u64 {
            st.apply_delta(3, "text", &"a".repeat(65), at(2700 + i * 100));
        }
        within_10_percent(st.live_rate(at(3700)).expect("a rate mid-stream"));
        // The ratio steps 1 and 2 taught, now that their real tokens are
        // over the floor: within 10% of the rough 0.28.
        let ratio = st.tokens_per_char();
        assert!(
            (ratio - 0.28).abs() <= 0.028,
            "the learned ratio {ratio} strays from 0.28 by more than 10%"
        );
    }

    /// Status strip (STEP 3): the compact number format at every edge —
    /// below 1000 the plain number, whole thousands below a million,
    /// millions with one decimal and the ".0" stripped.
    #[test]
    fn short_number_formats_the_strip_numbers() {
        assert_eq!(short_number(999), "999");
        assert_eq!(short_number(1000), "1K");
        assert_eq!(short_number(12_000), "12K");
        assert_eq!(short_number(820_000), "820K");
        assert_eq!(short_number(999_999), "999K");
        assert_eq!(short_number(1_000_000), "1M");
        assert_eq!(short_number(1_500_000), "1.5M");
        assert_eq!(short_number(2_500_000), "2.5M");
        assert_eq!(short_number(38_500_000), "38.5M");
        // Rounded to one decimal, ".0" stripped.
        assert_eq!(short_number(1_049_999), "1M");
        assert_eq!(short_number(1_050_000), "1.1M");
    }

    /// Status strip (STEP 3): the context percent and its amber threshold —
    /// 80 % up reads amber; no usage sample is `None`.
    #[test]
    fn context_percent_and_amber_threshold() {
        assert_eq!(context_percent(None, 131_072), None);
        assert_eq!(context_percent(Some(42_310), 131_072), Some((32, false)));
        assert_eq!(context_percent(Some(110_000), 131_072), Some((83, true)));
        assert_eq!(context_percent(Some(104_857), 131_072), Some((79, false)));
        assert_eq!(context_percent(Some(104_858), 131_072), Some((80, true)));
    }

    /// The 2026-12-24 task: the SPEED cell's third row — the average and
    /// the cache share at the left, joined with " · " and carrying only the
    /// parts that exist; the written tokens at the right.
    #[test]
    fn speed_detail_joins_average_and_cache_and_written() {
        assert_eq!(
            speed_detail(Some(180), Some(97), 1_100_000),
            ("avg 180 · cache 97%".to_string(), "1.1M written".to_string())
        );
        assert_eq!(
            speed_detail(Some(180), None, 1_100_000),
            ("avg 180".to_string(), "1.1M written".to_string())
        );
        assert_eq!(
            speed_detail(None, Some(97), 1_100_000),
            ("cache 97%".to_string(), "1.1M written".to_string())
        );
        assert_eq!(
            speed_detail(None, None, 0),
            (String::new(), "0 written".to_string())
        );
    }

    /// The 2026-12-24 task: the SPEED cell's tooltip — the read and the
    /// cached total beside it.
    #[test]
    fn tokens_tooltip_joins_read_and_cache() {
        assert_eq!(
            tokens_tooltip(1_500_000, 38_500_000),
            "1.5M read · 38.5M more came from the cache"
        );
    }

    /// The 2026-12-24 task: the CONTEXT cell's muted line — the tokens over
    /// the window and the tokens left until the engine compacts; "compacts
    /// next" at or over the summarize point; the dash without a usage sample.
    #[test]
    fn context_use_reports_tokens_and_summarize_point() {
        assert_eq!(
            context_use(Some(46_000), 131_072, Some(107_520)),
            "46K of 131K · 61K until it compacts"
        );
        assert_eq!(
            context_use(Some(110_000), 131_072, Some(107_520)),
            "110K of 131K · compacts next"
        );
        assert_eq!(context_use(Some(46_000), 131_072, None), "46K of 131K");
        assert_eq!(context_use(None, 131_072, None), "— of 131K");
    }

    /// The 2026-12-24 task: the `context/parts` event fills the field; a
    /// missing `parts` or a zero `window` leaves it as it is; `compaction/
    /// end` clears it — the old split is no longer true.
    #[test]
    fn context_parts_event_fills_and_compaction_clears() {
        let mut st = ChatState::new("");
        assert_eq!(st.context_parts, None);
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "step": 1, "total": 1250,
                    "compactAt": 107_520, "window": 131_072,
                    "parts": { "files": 0, "thinking": 0, "actions": 0,
                               "yours": 13, "notes": 0, "rules": 1237 } }),
        )));
        assert_eq!(
            st.context_parts,
            Some(ContextParts {
                files: 0,
                thinking: 0,
                actions: 0,
                yours: 13,
                notes: 0,
                rules: 1237,
                compact_at: 107_520,
                window: 131_072,
            })
        );
        // A missing `parts` leaves the field as it is.
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "compactAt": 107_520, "window": 131_072 }),
        )));
        assert_eq!(st.context_parts.map(|p| p.rules), Some(1237));
        // A zero `window` leaves it as it is.
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "compactAt": 0, "window": 0, "parts": { "files": 1 } }),
        )));
        assert_eq!(st.context_parts.map(|p| p.rules), Some(1237));
        // The compaction ends: the split is stale and cleared.
        st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
        assert_eq!(st.context_parts, None);
    }

    /// The 2026-12-29 task: the CONTEXT cell's figures follow the window
    /// the `context/parts` event carries — "158K of 262K" and 60% with a
    /// window of 262,144 — and with the default window exactly today's
    /// text.
    #[test]
    fn context_cell_follows_the_events_window() {
        let mut st = ChatState::new("");
        st.context_tokens = Some(158_000);
        // The engine's window of 262,144: the row reads "158K of 262K",
        // the percent 60, and the summarize point leaves 80K.
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "step": 1, "total": 158_000,
                    "compactAt": 238_592, "window": 262_144,
                    "parts": { "files": 0, "thinking": 0, "actions": 0,
                               "yours": 0, "notes": 0, "rules": 158_000 } }),
        )));
        let parts = st.context_parts.expect("the event filled the parts");
        assert_eq!(
            context_percent(Some(158_000), parts.window),
            Some((60, false))
        );
        assert_eq!(
            context_use(Some(158_000), parts.window, Some(parts.compact_at)),
            "158K of 262K · 80K until it compacts"
        );
        // The default window (131,072), the constant the cell used before
        // the listing: exactly today's text.
        assert_eq!(
            context_percent(Some(158_000), crate::CONTEXT_WINDOW),
            Some((120, true))
        );
        assert_eq!(
            context_use(Some(158_000), crate::CONTEXT_WINDOW, Some(107_520)),
            "158K of 131K · compacts next"
        );
    }

    /// The context detail task: the event's `largest` list fills
    /// `context_largest` — a path inside the session's folder shows
    /// relative to it, like the tool rows; a string that is no path inside
    /// the folder comes back as given; an older log without `largest`
    /// leaves the list empty; `compaction/end` clears it with the split.
    #[test]
    fn context_largest_event_fills_and_relativizes() {
        let mut st = ChatState::new("/home/jkzero/dsh-rs");
        assert!(st.context_largest.is_empty());
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "step": 1, "total": 1250,
                    "compactAt": 107_520, "window": 131_072,
                    "parts": { "files": 900, "thinking": 0, "actions": 0,
                               "yours": 13, "notes": 0, "rules": 337 },
                    "largest": [
                        { "label": "/home/jkzero/dsh-rs/crates/dsh-agent/src/agent_loop.rs",
                          "tokens": 11 },
                        { "label": "cargo test --release -p dsh-agent", "tokens": 5 },
                    ] }),
        )));
        assert_eq!(
            st.context_largest,
            vec![
                ("crates/dsh-agent/src/agent_loop.rs".to_string(), 11),
                ("cargo test --release -p dsh-agent".to_string(), 5),
            ],
            "the path shows relative to the folder, the command as given"
        );
        // An older log without `largest` leaves the list empty.
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "turn": 1, "compactAt": 107_520, "window": 131_072,
                    "parts": { "files": 1 } }),
        )));
        assert!(st.context_largest.is_empty());
        // The compaction ends: the list is cleared with the split.
        st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
        assert!(st.context_largest.is_empty());
        assert_eq!(st.context_parts, None);
    }

    /// The context detail task, the 2026-12-24 chart task: the history
    /// keeps the last 120 valid `context/parts` steps — their parts, not
    /// their totals — newest last, and `compaction/end` does not clear it:
    /// the drop after a compaction is what the detail chart shows.
    #[test]
    fn context_history_keeps_the_last_120_and_survives_compaction() {
        let mut st = ChatState::new("");
        assert!(st.context_history.is_empty());
        // 125 valid events: only the last 120 steps stay, newest last.
        for total in 1..=125 {
            st.apply(AppMsg::Event(env(
                "context/parts",
                json!({ "turn": 1, "total": total,
                        "compactAt": 107_520, "window": 131_072,
                        "parts": { "files": total, "thinking": 0, "actions": 0,
                                   "yours": 0, "notes": 0, "rules": 0 } }),
            )));
        }
        assert_eq!(st.context_history.len(), 120);
        assert_eq!(st.context_history.first().map(|p| p.files), Some(6));
        assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
        // An invalid event (a zero window) adds nothing.
        st.apply(AppMsg::Event(env(
            "context/parts",
            json!({ "total": 999, "compactAt": 0, "window": 0,
                    "parts": { "files": 1 } }),
        )));
        assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
        // The compaction ends: the split is cleared, the history stays.
        st.apply(AppMsg::Event(env("compaction/end", json!({ "turn": 1 }))));
        assert_eq!(st.context_parts, None);
        assert_eq!(st.context_history.len(), 120);
        assert_eq!(st.context_history.last().map(|p| p.files), Some(125));
    }

    /// Status strip (STEP 3): the token totals fold through the real event
    /// path — every `assistant/message` usage and every `compaction/summary`
    /// usage, read (new tokens only), written and cached — and a resumed
    /// session rebuilds them from the same events, since its log folds
    /// through `apply_event` too.
    #[test]
    fn token_totals_fold_messages_and_compactions() {
        let mut st = ChatState::new("");
        st.apply(assistant_message_with_usage(json!({
            "inputTokens": 1000, "cacheReadTokens": 4000, "outputTokens": 200
        })));
        assert_eq!(st.tokens_read, 1000);
        assert_eq!(st.tokens_written, 200);
        assert_eq!(st.tokens_cached, 4000);
        // A second message adds up; the context figure keeps following the
        // last usage only.
        st.apply(assistant_message_with_usage(json!({
            "inputTokens": 500, "cacheReadTokens": 100, "outputTokens": 900
        })));
        assert_eq!(st.tokens_read, 1500);
        assert_eq!(st.tokens_written, 1100);
        assert_eq!(st.tokens_cached, 4100);
        assert_eq!(st.context_tokens, Some(500 + 100 + 900));
        // A compaction's usage joins the totals and nothing else.
        st.apply(AppMsg::Event(env(
            "compaction/summary",
            json!({ "compactionId": "c1", "maxTokens": 1000,
                    "usage": { "inputTokens": 90_000, "cacheReadTokens": 5_000,
                               "outputTokens": 300 } }),
        )));
        assert_eq!(st.tokens_read, 91_500);
        assert_eq!(st.tokens_written, 1400);
        assert_eq!(st.tokens_cached, 9100);
        assert_eq!(st.context_tokens, Some(500 + 100 + 900)); // untouched
        // A compaction without usage changes nothing.
        st.apply(AppMsg::Event(env(
            "compaction/summary",
            json!({ "compactionId": "c2", "maxTokens": 1000, "usage": null }),
        )));
        assert_eq!(st.tokens_read, 91_500);
    }

    /// Piece: background commands — a `bash` call asking for
    /// `run_in_background` starts a detached job: the row shows "running"
    /// while the job runs and its exit code when the job ends, and the call's
    /// result ("started background job …") never flips it.
    #[test]
    fn background_job_row_shows_running_then_exit_code() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": { "command": "sleep 20", "run_in_background": true } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        assert!(tool.background);
        assert_eq!(tool.job, None); // no job/registered yet
        // The job registers: the row tracks it, the count rises.
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "sleep 20", "startedAt": 1,
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        assert_eq!(st.running_jobs, 1);
        let job = st.items[0].tool.as_ref().expect("the tool row").job.as_ref().expect("the job");
        assert_eq!(job.job_id, "bash-abc");
        assert!(job.running);
        assert_eq!(job.marker(), "⋯");
        assert_eq!(job.text(), "running");
        // The call's result ("started background job …") does not flip the row.
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "c1", "isError": false,
                "content": [ { "type": "text", "text": "started background job bash-abc" } ]
            } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        assert_eq!(tool.status, ToolStatus::Running); // untouched
        assert!(tool.job.as_ref().expect("the job").running);
        // The job ends clean: the row shows the exit code, the count drops.
        st.apply(AppMsg::Event(env(
            "job/settled",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "sleep 20", "startedAt": 1, "finishedAt": 2,
                    "status": "completed", "cause": "producer", "producerReported": true,
                    "detail": "exit code: 0",
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        assert_eq!(st.running_jobs, 0);
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        let job = tool.job.as_ref().expect("the job");
        assert!(!job.running);
        assert_eq!(job.marker(), "✓");
        assert_eq!(job.text(), "exit code: 0");
        assert!(job.ok);
        assert_eq!(tool.status, ToolStatus::Ok);
    }

    /// A background job that ends with a non-zero exit or a signal reads as a
    /// failure: the row shows ✗ with the settlement's detail.
    #[test]
    fn background_job_row_failure_shows_the_detail() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": { "command": "false", "run_in_background": true } }),
        )));
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "false", "startedAt": 1,
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        st.apply(AppMsg::Event(env(
            "job/settled",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "false", "startedAt": 1, "finishedAt": 2,
                    "status": "completed", "cause": "producer", "producerReported": true,
                    "detail": "exit code: 3",
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        let job = tool.job.as_ref().expect("the job");
        assert_eq!(job.marker(), "✗");
        assert_eq!(job.text(), "exit code: 3");
        assert!(!job.ok);
        assert_eq!(tool.status, ToolStatus::Error);
        // A killed job: the signal detail, ✗.
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c2", "name": "bash",
                    "arguments": { "command": "sleep 30", "run_in_background": true } }),
        )));
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-def", "owner": "s", "kind": "bash",
                    "label": "sleep 30", "startedAt": 1,
                    "toolCall": { "callId": "c2", "rootCallId": "c2" } }),
        )));
        st.apply(AppMsg::Event(env(
            "job/settled",
            json!({ "jobId": "bash-def", "owner": "s", "kind": "bash",
                    "label": "sleep 30", "startedAt": 1, "finishedAt": 2,
                    "status": "killed", "cause": "kill", "producerReported": true,
                    "detail": "signal: SIGTERM; reason: job_kill",
                    "toolCall": { "callId": "c2", "rootCallId": "c2" } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        let job = tool.job.as_ref().expect("the job");
        assert_eq!(job.marker(), "✗");
        assert_eq!(job.text(), "signal: SIGTERM; reason: job_kill");
        assert!(!job.ok);
    }

    /// Piece: background commands — the session's running jobs count folds
    /// through the same events, so a session opened from the sidebar shows
    /// it: one job 1, several N, none 0.
    #[test]
    fn running_job_count_folds() {
        let mut st = ChatState::new("");
        // No jobs: none.
        assert_eq!(st.running_jobs, 0);
        // One job registered: 1.
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-a", "owner": "s", "kind": "bash",
                    "label": "sleep 20", "startedAt": 1 }),
        )));
        assert_eq!(st.running_jobs, 1);
        // A second job: 2.
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-b", "owner": "s", "kind": "bash",
                    "label": "sleep 5", "startedAt": 2 }),
        )));
        assert_eq!(st.running_jobs, 2);
        // Both settle: none again.
        for id in ["bash-a", "bash-b"] {
            st.apply(AppMsg::Event(env(
                "job/settled",
                json!({ "jobId": id, "owner": "s", "kind": "bash", "label": "x",
                        "startedAt": 1, "finishedAt": 2, "status": "completed",
                        "cause": "producer", "producerReported": true,
                        "detail": "exit code: 0" }),
            )));
        }
        assert_eq!(st.running_jobs, 0);
    }

    /// A foreground `bash` call — even one the engine registers as a job — is
    /// driven by its result: `job/registered` / `job/settled` do not take the
    /// row over, so the footer's transient count never changes its marker.
    #[test]
    fn foreground_rows_are_driven_by_their_result() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": { "command": "false", "description": "fail" } }),
        )));
        assert!(!st.items[0].tool.as_ref().expect("the tool row").background);
        // The engine registers the call as a job and it settles (exit 1).
        st.apply(AppMsg::Event(env(
            "job/registered",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "false", "startedAt": 1,
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        st.apply(AppMsg::Event(env(
            "job/settled",
            json!({ "jobId": "bash-abc", "owner": "s", "kind": "bash",
                    "label": "false", "startedAt": 1, "finishedAt": 2,
                    "status": "completed", "cause": "producer", "producerReported": true,
                    "detail": "exit code: 1",
                    "toolCall": { "callId": "c1", "rootCallId": "c1" } }),
        )));
        // The result drives the row: exit 1 reads as a failure with its note.
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "c1", "isError": false,
                "content": [ { "type": "text", "text": "output\n[exit code: 1]" } ]
            } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        assert_eq!(tool.status, ToolStatus::Ok);
        assert_eq!(tool.result_note.as_deref(), Some("exit 1"));
        // The job tracked the row but did not set its status.
        assert!(!tool.job.as_ref().expect("the job").running);
    }

    /// A background call refused at the cap has no job: its result (the
    /// error) drives the row, which never shows "running".
    #[test]
    fn background_row_without_a_job_shows_the_result() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "c1", "name": "bash",
                    "arguments": { "command": "sleep 1", "run_in_background": true } }),
        )));
        // No job/registered (the cap refusal): the error result drives the row.
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 1, "message": {
                "role": "tool", "toolCallId": "c1", "isError": true,
                "content": [ { "type": "text", "text": "Error: at most 10 background jobs" } ]
            } }),
        )));
        let tool = st.items[0].tool.as_ref().expect("the tool row");
        assert!(tool.background);
        assert_eq!(tool.job, None);
        assert_eq!(tool.status, ToolStatus::Error);
    }

    /// A `user/message` of kind `auto-continue` — the agent going on by
    /// itself after a reply cut by the token limit — shows as one muted
    /// line per continue, numbered within the turn, never as a user bubble.
    #[test]
    fn an_auto_continue_shows_one_muted_line_per_cut() {
        let mut st = ChatState::new("");
        let cut_continue = |turn: u64| {
            AppMsg::Event(env(
                "user/message",
                json!({ "turn": turn, "step": 1, "source": { "kind": "auto-continue" },
                        "content": [ { "type": "text",
                            "text": "Your last reply was cut by the token limit" } ] }),
            ))
        };
        st.apply(AppMsg::Event(env(
            "turn/start",
            json!({ "turn": 1 }),
        )));
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        )));
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "hi" }
            ] }),
        )));
        st.apply(AppMsg::Event(env(
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                { "type": "text", "text": "half a thought" }
            ] } }),
        )));
        st.apply(cut_continue(1));
        st.apply(cut_continue(1));
        // The next turn starts a fresh count.
        st.apply(AppMsg::Event(env(
            "turn/start",
            json!({ "turn": 2 }),
        )));
        st.apply(cut_continue(2));

        let summary = summarize(&st.items);
        assert_eq!(
            summary,
            vec![
                (ItemKind::User, "hi".to_string()),
                (ItemKind::AssistantText, "half a thought".to_string()),
                (
                    ItemKind::Notice,
                    "Reply cut, going on by itself (1 of 2)".to_string()
                ),
                (
                    ItemKind::Notice,
                    "Reply cut, going on by itself (2 of 2)".to_string()
                ),
                (
                    ItemKind::Notice,
                    "Reply cut, going on by itself (1 of 2)".to_string()
                ),
            ],
            "the continues show as muted lines, never as user bubbles"
        );
    }

    /// A reply that was not cut ends the run of cut replies, in the middle
    /// of a turn: the app follows agent_loop.rs, where `continues` goes
    /// back to 0 after every reply that was not cut. The app learns of it
    /// from the `tool/call` — a cut reply drops its tool calls, so a tool
    /// call only ever follows a reply that was not cut. Cut, normal, cut,
    /// cut in one turn shows 1 of 2, 1 of 2, 2 of 2 — never "3 of 2".
    #[test]
    fn a_reply_that_was_not_cut_resets_the_continue_count() {
        let mut st = ChatState::new("");
        let cut_continue = || {
            AppMsg::Event(env(
                "user/message",
                json!({ "turn": 1, "step": 1, "source": { "kind": "auto-continue" },
                        "content": [ { "type": "text",
                            "text": "Your last reply was cut by the token limit" } ] }),
            ))
        };
        let assistant = |text: &str| {
            AppMsg::Event(env(
                "assistant/message",
                json!({ "turn": 1, "step": 1, "message": { "role": "assistant", "content": [
                    { "type": "text", "text": text }
                ] } }),
            ))
        };
        st.apply(AppMsg::Event(env(
            "turn/start",
            json!({ "turn": 1 }),
        )));
        // Step 1: cut by the token limit, the agent goes on by itself.
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        )));
        st.apply(AppMsg::Event(env(
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" }, "content": [
                { "type": "text", "text": "hi" }
            ] }),
        )));
        st.apply(assistant("half a thought"));
        st.apply(cut_continue());
        // Step 2: a reply that was not cut, with a tool call. The tool/call
        // is the mark the app has that the reply was not cut.
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 2 }),
        )));
        st.apply(assistant("let me read"));
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 2, "callId": "call-1", "name": "read",
                    "arguments": "{\"file_path\":\"seed.txt\"}" }),
        )));
        st.apply(AppMsg::Event(env(
            "tool/result",
            json!({ "turn": 1, "step": 2, "message": { "role": "tool",
                    "toolCallId": "call-1",
                    "content": [ { "type": "text", "text": "seed" } ] } }),
        )));
        st.apply(AppMsg::Event(env(
            "step/end",
            json!({ "turn": 1, "step": 2 }),
        )));
        // Step 3: cut again — the count starts over at 1, not 2.
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 3 }),
        )));
        st.apply(assistant("half again"));
        st.apply(cut_continue());
        // Step 4: cut once more — the count reaches 2.
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 4 }),
        )));
        st.apply(assistant("and again cut"));
        st.apply(cut_continue());

        let notices: Vec<String> = summarize(&st.items)
            .into_iter()
            .filter(|(kind, _)| *kind == ItemKind::Notice)
            .map(|(_, text)| text)
            .collect();
        assert_eq!(
            notices,
            vec![
                "Reply cut, going on by itself (1 of 2)".to_string(),
                "Reply cut, going on by itself (1 of 2)".to_string(),
                "Reply cut, going on by itself (2 of 2)".to_string(),
            ],
            "the normal reply ended the run: 1, 1, 2 — never 3 of 2"
        );
    }

    // --- dsh's todo_write: the session's task list ---

    /// A `todo_write` tool/call event whose arguments carry `todos`.
    fn todo_write_event(todos: Value) -> AppMsg {
        AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "tw", "name": "todo_write",
                    "arguments": { "todos": todos } }),
        ))
    }

    #[test]
    fn todo_write_replaces_the_list() {
        let mut st = ChatState::new("");
        assert!(st.todos.is_none(), "no list before the first todo_write");

        // First call: three entries, one of each status.
        st.apply(todo_write_event(json!([
            { "content": "read the repo", "status": "completed" },
            { "content": "write the tool", "status": "in_progress" },
            { "content": "ship it", "status": "pending" },
        ])));
        let list = st.todos.as_ref().expect("the list exists after a todo_write");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].status, TodoStatus::Completed);
        assert_eq!(list[1].status, TodoStatus::InProgress);
        assert_eq!(list[2].status, TodoStatus::Pending);
        assert_eq!(todo_header(list), "1 of 3");

        // A second call replaces the whole list (dsh replaces, never merges).
        st.apply(todo_write_event(json!([
            { "content": "only one", "status": "pending" },
        ])));
        let list = st.todos.as_ref().expect("the list exists");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "only one");
        assert_eq!(todo_header(list), "0 of 1");
    }

    #[test]
    fn todo_write_arguments_as_a_string_are_parsed() {
        // The wire carries the arguments as a JSON string; the card reads them.
        let mut st = ChatState::new("");
        let args = json!({ "todos": [ { "content": "from a string", "status": "pending" } ] });
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "tw", "name": "todo_write",
                    "arguments": args.to_string() }),
        )));
        let list = st.todos.as_ref().expect("the list exists");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "from a string");
    }

    #[test]
    fn todo_write_without_a_todos_array_leaves_the_list() {
        let mut st = ChatState::new("");
        st.apply(todo_write_event(json!([
            { "content": "keep me", "status": "pending" },
        ])));
        // A call with no `todos` array is not a list update: the list stays.
        st.apply(AppMsg::Event(env(
            "tool/call",
            json!({ "turn": 1, "step": 1, "callId": "tw2", "name": "todo_write",
                    "arguments": { "note": "no todos here" } }),
        )));
        let list = st.todos.as_ref().expect("the list still exists");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "keep me");
    }

    #[test]
    fn todo_entries_skip_malformed_items() {
        let mut st = ChatState::new("");
        st.apply(todo_write_event(json!([
            { "content": "good", "status": "pending" },
            { "status": "pending" },
            { "content": "bad status", "status": "sideways" },
        ])));
        let list = st.todos.as_ref().expect("the list exists");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "good");
    }

    #[test]
    fn resumed_session_rebuilds_the_list_from_its_events() {
        // A session opened from the sidebar folds its whole log through the
        // same events; the task list rebuilds from the todo_write calls in it.
        let mut st = ChatState::new("");
        let log = vec![
            env("tool/call", json!({ "turn": 1, "step": 1, "callId": "a", "name": "read",
                    "arguments": { "path": "PLAN.md" } })),
            env("tool/call", json!({ "turn": 1, "step": 2, "callId": "b", "name": "todo_write",
                    "arguments": { "todos": [
                        { "content": "first", "status": "completed" },
                        { "content": "second", "status": "pending" },
                    ] } })),
            env("tool/call", json!({ "turn": 1, "step": 3, "callId": "c", "name": "todo_write",
                    "arguments": { "todos": [
                        { "content": "rebuilt", "status": "in_progress" },
                    ] } })),
        ];
        for event in log {
            st.apply(AppMsg::Event(event));
        }
        let list = st.todos.as_ref().expect("the list rebuilds on resume");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].content, "rebuilt");
        assert_eq!(list[0].status, TodoStatus::InProgress);
        assert_eq!(todo_header(list), "0 of 1");
    }

    #[test]
    fn todo_status_markers_and_header() {
        assert_eq!(TodoStatus::Completed.marker(), "✓");
        assert_eq!(TodoStatus::InProgress.marker(), "▶");
        assert_eq!(TodoStatus::Pending.marker(), "○");
        assert_eq!(TodoStatus::parse("in_progress"), Some(TodoStatus::InProgress));
        assert_eq!(TodoStatus::parse("nope"), None);

        let todos = vec![
            TodoEntry { content: "a".into(), status: TodoStatus::Completed },
            TodoEntry { content: "b".into(), status: TodoStatus::Completed },
            TodoEntry { content: "c".into(), status: TodoStatus::Completed },
            TodoEntry { content: "d".into(), status: TodoStatus::InProgress },
            TodoEntry { content: "e".into(), status: TodoStatus::Pending },
            TodoEntry { content: "f".into(), status: TodoStatus::Pending },
            TodoEntry { content: "g".into(), status: TodoStatus::Pending },
        ];
        assert_eq!(todo_header(&todos), "3 of 7");
    }

    // The 2026-12-21 task: a turn that ends with the task list still
    // unfinished must never show an item as running — the card goes stale
    // ("not updated" in the header, the neutral mark on the in-progress
    // item) until the next `todo_write` or a new turn.

    fn turn_start_event() -> AppMsg {
        AppMsg::Event(env("turn/start", json!({ "turn": 1 })))
    }

    fn turn_end_event() -> AppMsg {
        AppMsg::Event(env("turn/end", json!({ "turn": 1, "reason": "completed" })))
    }

    #[test]
    fn a_turn_ending_with_an_unfinished_list_leaves_the_card_stale() {
        let mut st = ChatState::new("");
        assert!(!st.todos_stale, "a fresh card is not stale");

        // The real 170-step session: one item of four done, step 2 marked
        // in progress, then the turn ends without another todo_write.
        st.apply(turn_start_event());
        st.apply(todo_write_event(json!([
            { "content": "read the sources", "status": "completed" },
            { "content": "wire the reminder", "status": "in_progress" },
            { "content": "fix the window", "status": "pending" },
            { "content": "run the suites", "status": "pending" },
        ])));
        assert!(!st.todos_stale, "the list arrived fresh");
        st.apply(turn_end_event());

        assert!(st.todos_stale, "the turn ended with items unfinished");
        let list = st.todos.as_ref().expect("the list stays");
        assert_eq!(todo_header(list), "1 of 4");
        assert_eq!(todo_header_not_updated(list), "1 of 4 - not updated");
        // The in-progress item takes the neutral mark while stale.
        assert_eq!(todo_shown_status(list[1].status, true), TodoStatus::Pending);
        assert_eq!(todo_shown_status(list[1].status, true).marker(), "○");
        // Completed and pending entries are untouched by staleness.
        assert_eq!(todo_shown_status(list[0].status, true), TodoStatus::Completed);
        assert_eq!(todo_shown_status(list[2].status, true), TodoStatus::Pending);
    }

    #[test]
    fn the_next_todo_write_returns_the_card_to_normal() {
        let mut st = ChatState::new("");
        st.apply(turn_start_event());
        st.apply(todo_write_event(json!([
            { "content": "one", "status": "in_progress" },
            { "content": "two", "status": "pending" },
        ])));
        st.apply(turn_end_event());
        assert!(st.todos_stale);

        // The model writes again (still unfinished): the list is fresh, so
        // the card returns to normal whatever the list says.
        st.apply(todo_write_event(json!([
            { "content": "one", "status": "completed" },
            { "content": "two", "status": "in_progress" },
        ])));
        assert!(!st.todos_stale, "a todo_write returns the card to normal");
        let list = st.todos.as_ref().expect("the list updated");
        assert_eq!(todo_header(list), "1 of 2");
        // A fresh card shows the in-progress item as running again.
        assert_eq!(todo_shown_status(list[1].status, false), TodoStatus::InProgress);
        assert_eq!(todo_shown_status(list[1].status, false).marker(), "▶");
    }

    #[test]
    fn a_new_turn_returns_the_card_to_normal() {
        let mut st = ChatState::new("");
        st.apply(turn_start_event());
        st.apply(todo_write_event(json!([
            { "content": "one", "status": "in_progress" },
        ])));
        st.apply(turn_end_event());
        assert!(st.todos_stale);

        // A new turn starts: the card returns to normal even without a new
        // todo_write.
        st.apply(turn_start_event());
        assert!(!st.todos_stale, "a new turn returns the card to normal");
        let list = st.todos.as_ref().expect("the list stays");
        assert_eq!(todo_shown_status(list[0].status, false), TodoStatus::InProgress);
    }

    #[test]
    fn an_all_completed_list_never_goes_stale() {
        let mut st = ChatState::new("");
        st.apply(turn_start_event());
        st.apply(todo_write_event(json!([
            { "content": "done", "status": "completed" },
        ])));
        st.apply(turn_end_event());
        assert!(!st.todos_stale, "nothing is unfinished, nothing is stale");
        let list = st.todos.as_ref().expect("the list stays");
        assert_eq!(todo_header(list), "1 of 1");
        assert_eq!(todo_header_not_updated(list), "1 of 1 - not updated");
        // The header variant exists for the card; the card itself only uses
        // it while stale.
        assert_eq!(todo_shown_status(list[0].status, false), TodoStatus::Completed);
    }

    #[test]
    fn a_session_without_a_list_never_goes_stale() {
        let mut st = ChatState::new("");
        st.apply(turn_start_event());
        st.apply(turn_end_event());
        assert!(!st.todos_stale, "no list, no staleness");
        assert!(!todos_unfinished(&st.todos));
        // A cleared list (todos: []) is a list with nothing unfinished.
        st.apply(todo_write_event(json!([])));
        st.apply(turn_end_event());
        assert!(!st.todos_stale, "an empty list is never unfinished");
    }

    // STEP 1 of the status strip task: the pure step count. Today the card
    // and the running row show finished/total, so "3/5" appears while the
    // fourth item is running; the count leads with the current position.

    fn entry(content: &str, status: TodoStatus) -> TodoEntry {
        TodoEntry {
            content: content.into(),
            status,
        }
    }

    #[test]
    fn step_detection_reads_the_step_prefix() {
        assert!(item_starts_with_step_number("STEP 1/4 — read the repo"));
        assert!(item_starts_with_step_number("STEP 12 done"));
        // The word, whitespace, then a digit — nothing else counts.
        assert!(!item_starts_with_step_number("step 1 lowercase"));
        assert!(!item_starts_with_step_number("STEP without a number"));
        assert!(!item_starts_with_step_number("STEP1 no space"));
        assert!(!item_starts_with_step_number("read the repo"));
    }

    #[test]
    fn strip_step_prefix_removes_only_the_counted_prefix() {
        // The counted prefix and its separator go; the text stays.
        assert_eq!(strip_step_prefix("STEP 3/4 wire the reminder"), "wire the reminder");
        assert_eq!(strip_step_prefix("STEP 1/4: close the holes"), "close the holes");
        assert_eq!(strip_step_prefix("STEP 1/4 — read the repo"), "read the repo");
        assert_eq!(strip_step_prefix("STEP 12 done"), "done");
        assert_eq!(strip_step_prefix("STEP 3/4"), "");
        // Anything else comes back unchanged.
        assert_eq!(strip_step_prefix("read the repo"), "read the repo");
        assert_eq!(strip_step_prefix("STEP without a number"), "STEP without a number");
        assert_eq!(strip_step_prefix("step 1 lowercase"), "step 1 lowercase");
        assert_eq!(strip_step_prefix("STEP1 no space"), "STEP1 no space");
    }

    #[test]
    fn a_list_without_step_prefix_counts_every_item_and_says_task() {
        let todos = vec![
            entry("read the sources", TodoStatus::Completed),
            entry("wire the reminder", TodoStatus::InProgress),
            entry("fix the window", TodoStatus::Pending),
            entry("run the suites", TodoStatus::Pending),
        ];
        let count = step_count(&todos, false).expect("a list counts");
        assert_eq!(count.word, "TASK");
        assert_eq!(count.total, 4);
        assert_eq!(count.completed, 1);
        // The current position: the in-progress item, not the finished count.
        assert_eq!(count.current, 2);
        assert_eq!(count.current_content.as_deref(), Some("wire the reminder"));
        // progress = (1 + 0.5) / 4.
        assert!((count.progress - 0.375).abs() < 1e-9);
        assert_eq!(count.half, Some(1));
    }

    #[test]
    fn a_list_with_step_prefix_counts_only_the_numbered_items() {
        let todos = vec![
            entry("STEP 1/4 read", TodoStatus::Completed),
            entry("STEP 2/4 wire", TodoStatus::Completed),
            entry("STEP 3/4 test", TodoStatus::InProgress),
            entry("STEP 4/4 report", TodoStatus::Pending),
            // Not counted, but still in the list.
            entry("extra note", TodoStatus::Pending),
        ];
        let count = step_count(&todos, false).expect("a numbered list counts");
        assert_eq!(count.word, "STEP");
        assert_eq!(count.total, 4, "the unnumbered item does not count");
        assert_eq!(count.completed, 2);
        assert_eq!(count.current, 3);
        assert_eq!(count.current_content.as_deref(), Some("STEP 3/4 test"));
        assert!((count.progress - 0.625).abs() < 1e-9);
        assert_eq!(count.half, Some(2));
    }

    #[test]
    fn current_falls_back_to_the_first_pending_item() {
        let todos = vec![
            entry("one", TodoStatus::Completed),
            entry("two", TodoStatus::Completed),
            entry("three", TodoStatus::Pending),
            entry("four", TodoStatus::Pending),
        ];
        let count = step_count(&todos, false).expect("a list counts");
        assert_eq!(count.current, 3, "no item runs, so the first pending one");
        assert_eq!(count.current_content.as_deref(), Some("three"));
        assert_eq!(count.half, Some(2));
    }

    #[test]
    fn an_all_done_list_says_done_with_progress_one() {
        let todos = vec![
            entry("STEP 1/4", TodoStatus::Completed),
            entry("STEP 2/4", TodoStatus::Completed),
            entry("STEP 3/4", TodoStatus::Completed),
            entry("STEP 4/4", TodoStatus::Completed),
        ];
        let count = step_count(&todos, false).expect("a list counts");
        assert_eq!(count.word, "DONE");
        assert_eq!(count.current, 4);
        assert_eq!(count.total, 4);
        assert_eq!(count.progress, 1.0);
        assert_eq!(count.half, None, "nothing is half lit when all are done");
        assert_eq!(count.current_content, None);
    }

    #[test]
    fn progress_caps_at_97_percent_until_all_are_done() {
        // 19 of 20 done: (19 + 0.5) / 20 = 0.975, over the cap.
        let mut todos: Vec<TodoEntry> = (0..19)
            .map(|i| entry(&format!("item {i}"), TodoStatus::Completed))
            .collect();
        todos.push(entry("item last", TodoStatus::InProgress));
        let count = step_count(&todos, false).expect("a list counts");
        assert!((count.progress - 0.97).abs() < 1e-9);
        // One item left, not done: the cap holds.
        todos[19].status = TodoStatus::Pending;
        let count = step_count(&todos, false).expect("a list counts");
        assert!((count.progress - 0.97).abs() < 1e-9);
    }

    #[test]
    fn a_stale_list_darkens_the_half_segment_but_keeps_the_count() {
        let todos = vec![
            entry("STEP 1/3", TodoStatus::Completed),
            entry("STEP 2/3", TodoStatus::InProgress),
            entry("STEP 3/3", TodoStatus::Pending),
        ];
        let count = step_count(&todos, true).expect("a list counts");
        assert_eq!(count.current, 2);
        assert_eq!(count.half, None, "the turn ended: no half-lit segment");
        // A fresh list keeps the half-lit current segment.
        let fresh = step_count(&todos, false).expect("a list counts");
        assert_eq!(fresh.half, Some(1));
    }

    #[test]
    fn an_empty_list_has_no_count() {
        assert!(step_count(&[], false).is_none());
    }

    #[test]
    fn a_dead_server_with_an_unfinished_list_leaves_the_card_stale() {
        let mut st = ChatState::new("");
        st.apply(turn_start_event());
        st.apply(todo_write_event(json!([
            { "content": "one", "status": "in_progress" },
            { "content": "two", "status": "pending" },
        ])));
        // The connection dies mid-turn: the turn ended without a
        // todo_write, so the card must not claim anything is running.
        st.apply(AppMsg::Died { reason: "connection closed".into() });
        assert!(st.todos_stale, "a dead server ends the turn like turn/end");
        let list = st.todos.as_ref().expect("the list stays");
        assert_eq!(todo_shown_status(list[0].status, true), TodoStatus::Pending);
    }

    // -------------------------------------------------------------------------
    // Piece 11: the file-changes card — parsing and state
    // -------------------------------------------------------------------------

    /// A `session.changes` payload in the exact shape serve.rs sends: a mix
    /// of the four statuses, a rename with its old path, and the totals.
    fn changes_payload() -> Value {
        json!({
            "sessionId": "session-12345678-1234-4123-8123-123456789abc",
            "turn": 3,
            "files": [
                { "path": "src/a.rs", "oldPath": null, "status": "modified",
                  "added": 5, "removed": 2, "binary": false,
                  "diff": "@@ -1 +1 @@\n-old\n+new\n ctx\n", "diffCut": false },
                { "path": "src/new.rs", "oldPath": null, "status": "added",
                  "added": 10, "removed": 0, "binary": false,
                  "diff": "@@ -0 +1 @@\n+brand\n", "diffCut": false },
                { "path": "src/gone.rs", "oldPath": null, "status": "deleted",
                  "added": 0, "removed": 7, "binary": false,
                  "diff": "@@ -1 +0 @@\n-gone\n", "diffCut": false },
                { "path": "src/b.rs", "oldPath": "src/old_b.rs", "status": "renamed",
                  "added": 1, "removed": 1, "binary": false,
                  "diff": "@@ -1 +1 @@\n-x\n+y\n", "diffCut": false },
            ],
            "added": 16,
            "removed": 10,
            "filesCut": false,
            "totalCut": false,
        })
    }

    #[test]
    fn parse_reads_a_full_report() {
        let tc = parse_turn_changes(&changes_payload()).expect("a full report parses");
        assert_eq!(tc.turn, 3);
        assert_eq!(tc.added, 16);
        assert_eq!(tc.removed, 10);
        assert!(!tc.files_cut && !tc.total_cut);
        assert_eq!(tc.files.len(), 4);

        let a = &tc.files[0];
        assert_eq!(a.path, "src/a.rs");
        assert_eq!(a.status, FileChangeStatus::Modified);
        assert_eq!(a.added, 5);
        assert_eq!(a.removed, 2);
        assert!(!a.binary);
        assert_eq!(a.diff, "@@ -1 +1 @@\n-old\n+new\n ctx\n");
        assert!(!a.diff_cut);
        assert_eq!(a.old_path, None);

        assert_eq!(tc.files[1].status, FileChangeStatus::Added);
        assert_eq!(tc.files[2].status, FileChangeStatus::Deleted);

        let ren = &tc.files[3];
        assert_eq!(ren.status, FileChangeStatus::Renamed);
        assert_eq!(ren.old_path.as_deref(), Some("src/old_b.rs"));
    }

    #[test]
    fn parse_rejects_reports_with_no_files() {
        // No `files` key at all.
        assert!(parse_turn_changes(&json!({ "turn": 1 })).is_none());
        // An empty list: a card with nothing in it is never shown.
        assert!(parse_turn_changes(&json!({ "turn": 1, "files": [] })).is_none());
        // A file with no path cannot be named: the whole report is malformed.
        assert!(
            parse_turn_changes(&json!({ "turn": 1, "files": [ { "status": "added" } ] }))
                .is_none()
        );
    }

    #[test]
    fn parse_tolerates_missing_and_unknown_fields() {
        // A file with an unknown status reads as modified (the safe middle);
        // missing counts read as zero; a missing diff reads as empty.
        let params = json!({
            "turn": 1,
            "files": [ { "path": "x.rs", "status": "teleported" } ],
        });
        let tc = parse_turn_changes(&params).expect("a minimal file parses");
        assert_eq!(tc.files[0].status, FileChangeStatus::Modified);
        assert_eq!(tc.files[0].added, 0);
        assert_eq!(tc.files[0].removed, 0);
        assert_eq!(tc.files[0].diff, "");
        assert!(!tc.files[0].diff_cut);
        assert_eq!(tc.turn, 1);
        assert_eq!(tc.added, 0);
    }

    #[test]
    fn status_marker_and_wire_string_round_trip() {
        for (status, wire, marker) in [
            (FileChangeStatus::Added, "added", "A"),
            (FileChangeStatus::Modified, "modified", "M"),
            (FileChangeStatus::Deleted, "deleted", "D"),
            (FileChangeStatus::Renamed, "renamed", "R"),
        ] {
            assert_eq!(status.marker(), marker);
            // The wire string the server sends parses back to the status.
            assert_eq!(FileChangeStatus::parse(wire), Some(status));
        }
        assert_eq!(FileChangeStatus::parse("teleported"), None);
    }

    #[test]
    fn apply_appends_a_card_for_a_notification() {
        let mut st = ChatState::new("");
        let before = st.items.len();
        let ch = st.apply(AppMsg::SessionChanges(changes_payload()));
        assert_eq!(ch.appended, 1);
        assert_eq!(st.items.len(), before + 1);
        let item = st.items.last().expect("the card is appended");
        assert_eq!(item.kind, ItemKind::FileChanges);
        assert!(!item.open, "the card starts folded");
        let tc = item.changes.as_ref().expect("the card carries the changes");
        assert_eq!(tc.turn, 3);
        assert_eq!(tc.files.len(), 4);
    }

    #[test]
    fn apply_shows_no_card_for_an_empty_notification() {
        let mut st = ChatState::new("");
        let before = st.items.len();
        let ch = st.apply(AppMsg::SessionChanges(json!({ "turn": 1, "files": [] })));
        assert_eq!(ch.appended, 0);
        assert_eq!(st.items.len(), before, "no card, no row");
    }

    #[test]
    fn toggle_changes_card_folds_and_unfolds() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::SessionChanges(changes_payload()));
        let idx = st.items.len() - 1;
        assert!(!st.items[idx].open);
        st.toggle_changes_card(idx);
        assert!(st.items[idx].open, "a click unfolds the card");
        st.toggle_changes_card(idx);
        assert!(!st.items[idx].open, "a second click folds it again");
        // The toggle only touches file-changes rows: a user-message row
        // (a different kind) ignores it.
        let before = st.items.len();
        st.apply(AppMsg::Event(env("user/message", json!({
            "turn": 1, "step": 1, "source": { "kind": "user" },
            "content": [ { "type": "text", "text": "hi" } ]
        }))));
        assert_eq!(st.items.len(), before + 1, "the event adds a row");
        let other = st.items.len() - 1;
        assert_eq!(st.items[other].kind, ItemKind::User);
        st.toggle_changes_card(other);
        assert!(!st.items[other].open, "a non-card row ignores the toggle");
    }

    #[test]
    fn a_saved_report_parses_like_a_live_notification() {
        // The report saved beside the log is the same payload the server
        // sends; reopening a session parses it through the same function.
        let saved = changes_payload();
        let live = parse_turn_changes(&saved).expect("the saved report parses");
        let mut st = ChatState::new("");
        st.apply(AppMsg::SessionChanges(saved));
        assert_eq!(
            st.items.last().and_then(|i| i.changes.as_ref()),
            Some(&live)
        );
    }

    // ---- File panel task (Juan 2026-12-24): the diff as edits ---------

    /// One hunk changes one line and, after two context lines, adds
    /// another: two edits, each holding the context lines around its run.
    /// A second hunk with only a removed line adds nothing.
    #[test]
    fn edits_from_diff_reads_each_run() {
        let diff = [
            "@@ -1,6 +1,7 @@",
            " ctx0",
            " ctx1",
            "-old line",
            "+new line",
            " ctx2",
            " ctx3",
            "+another line",
            " ctx4",
            "@@ -10,3 +10,2 @@",
            " keep",
            "-gone",
            " stay",
        ]
        .join("\n");
        let edits = edits_from_diff(&diff);
        assert_eq!(edits.len(), 2, "the second hunk adds nothing");
        assert_eq!(
            edits[0],
            FileEdit {
                old: "ctx0\nctx1\nold line\nctx2\nctx3".to_string(),
                new: "ctx0\nctx1\nnew line\nctx2\nctx3".to_string(),
                all: false,
            }
        );
        assert_eq!(
            edits[1],
            FileEdit {
                old: "ctx2\nctx3\nctx4".to_string(),
                new: "ctx2\nctx3\nanother line\nctx4".to_string(),
                all: false,
            }
        );
    }

    /// `edits_of` reads the FileChanges cards too: a modified file's
    /// relative path, joined to the session folder, gives the edits of its
    /// diff; an Added file contributes nothing.
    #[test]
    fn edits_of_reads_the_cards_files() {
        let mut st = ChatState::new("/home/jk/work");
        st.apply(AppMsg::SessionChanges(json!({
            "turn": 1,
            "files": [
                { "path": "src/a.rs", "oldPath": null, "status": "modified",
                  "added": 1, "removed": 1, "binary": false,
                  "diff": "@@ -1 +1 @@\n-old\n+new\n", "diffCut": false },
                { "path": "src/new.rs", "oldPath": null, "status": "added",
                  "added": 2, "removed": 0, "binary": false,
                  "diff": "@@ -0 +1,2 @@\n+one\n+two\n", "diffCut": false },
            ],
            "added": 3,
            "removed": 1,
            "filesCut": false,
            "totalCut": false,
        })));
        assert_eq!(
            st.edits_of("/home/jk/work/src/a.rs"),
            vec![FileEdit {
                old: "old".to_string(),
                new: "new".to_string(),
                all: false,
            }],
            "the card's diff gives its edit, the path joined to the folder"
        );
        assert!(
            st.edits_of("/home/jk/work/src/new.rs").is_empty(),
            "an Added file contributes nothing"
        );
    }

    // ---- Window dock task STEP 4: grouped agent steps ----------------

    fn step_tool(name: &str, status: ToolStatus, time: Option<u64>) -> Item {
        Item {
            kind: ItemKind::ToolCall,
            text: String::new(),
            tool: Some(ToolInfo {
                name: name.to_string(),
                args: String::new(),
                status,
                result_note: None,
                background: false,
                job: None,
                file: None,
                edit: None,
            }),
            open: false,
            approval: None,
            changes: None,
            time,
        }
    }

    fn step_item(kind: ItemKind) -> Item {
        Item {
            kind,
            text: String::new(),
            tool: None,
            open: false,
            approval: None,
            changes: None,
            time: None,
        }
    }

    /// Window dock task STEP 4: an event's `time` — the wire's millisecond
    /// number and the fixtures' RFC 3339 string — becomes epoch millis;
    /// anything else is `None`.
    #[test]
    fn event_time_reads_millis_and_rfc3339() {
        assert_eq!(
            event_time_millis(&json!(1_704_067_200_123u64)),
            Some(1_704_067_200_123),
            "the wire's number passes through"
        );
        assert_eq!(
            event_time_millis(&json!("2024-01-01T00:00:00Z")),
            Some(1_704_067_200_000)
        );
        assert_eq!(
            event_time_millis(&json!("2026-12-18T00:00:00Z")),
            Some(1_797_552_000_000),
            "the fixtures' time string"
        );
        // A zone offset moves the instant, not the wall clock.
        assert_eq!(
            event_time_millis(&json!("2024-01-01T05:00:00+05:00")),
            Some(1_704_067_200_000)
        );
        // Fractions count toward the millisecond.
        assert_eq!(
            event_time_millis(&json!("2024-01-01T00:00:00.250Z")),
            Some(1_704_067_200_250)
        );
        assert_eq!(event_time_millis(&json!("not a time")), None);
        assert_eq!(event_time_millis(&Value::Null), None);
    }

    /// Window dock task STEP 4: three in a row group; every breaker —
    /// assistant text, user, notice, approval, file changes, an edit /
    /// write / apply_patch call and a failed call — splits the run and
    /// stays visible.
    #[test]
    fn what_breaks_a_run() {
        let read = || step_tool("read", ToolStatus::Ok, None);
        let three = || vec![step_item(ItemKind::Reasoning), read(), read()];
        // Three in a row: one run.
        assert_eq!(agent_step_runs(&three(), false).len(), 1);
        // A run of two does not group.
        let two = vec![step_item(ItemKind::Reasoning), read()];
        assert!(agent_step_runs(&two, false).is_empty());
        // Every breaker splits the run: two members on each side stay under
        // three unless the breaker is ignored, which would make one run of
        // five.
        let pair = || vec![step_item(ItemKind::Reasoning), read()];
        for breaker in [
            step_item(ItemKind::AssistantText),
            step_item(ItemKind::User),
            step_item(ItemKind::Notice),
            step_item(ItemKind::Approval),
            step_item(ItemKind::FileChanges),
            step_tool("edit", ToolStatus::Ok, None),
            step_tool("write", ToolStatus::Ok, None),
            step_tool("apply_patch", ToolStatus::Ok, None),
            step_tool("bash", ToolStatus::Error, None),
        ] {
            let mut items = pair();
            items.push(breaker.clone());
            let mut after = pair();
            items.append(&mut after);
            assert!(
                agent_step_runs(&items, false).is_empty(),
                "{:?} did not break the run",
                breaker.kind
            );
        }
        // The breakers themselves stay visible: a notice in the middle of
        // six members leaves one run after it.
        let items = vec![
            read(),
            read(),
            step_item(ItemKind::Notice),
            read(),
            read(),
            read(),
        ];
        let runs = agent_step_runs(&items, false);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].start, 3, "the run starts after the notice");
        assert_eq!(runs[0].len, 3);
    }

    /// Window dock task STEP 4: the fold line's text — the task's example,
    /// zero parts out, singulars, and the worked time left out under 5
    /// seconds.
    #[test]
    fn the_fold_line_text() {
        assert_eq!(
            step_run_text(9, Some("4m 12s"), 9, 6, 5),
            "Worked 4m 12s · read 9 files, 6 searches, 5 commands"
        );
        // Zero parts go out.
        assert_eq!(
            step_run_text(1, Some("12s"), 1, 0, 0),
            "Worked 12s · read 1 file"
        );
        assert_eq!(step_run_text(2, None, 0, 2, 0), "2 searches");
        // No time and no counts: the length.
        assert_eq!(step_run_text(3, None, 0, 0, 0), "3 steps");
        // The duration label's shapes.
        assert_eq!(run_duration_label(4 * 60_000 + 12_000), "4m 12s");
        assert_eq!(run_duration_label(4 * 60_000), "4m");
        assert_eq!(run_duration_label(12_000), "12s");
        assert_eq!(run_duration_label(3_600_000 + 5 * 60_000), "1h 5m");
    }

    /// Window dock task STEP 4: a run counts its tools and times itself
    /// from the first item to the last result; under 5 seconds the worked
    /// time goes out.
    #[test]
    fn a_run_counts_its_tools_and_times_itself() {
        let items = vec![
            step_tool("read", ToolStatus::Ok, Some(100_000)),
            step_tool("grep", ToolStatus::Ok, Some(101_000)),
            step_tool("bash", ToolStatus::Ok, Some(102_000)),
            step_tool("glob", ToolStatus::Ok, Some(252_000)), // 152 s later
        ];
        let runs = agent_step_runs(&items, false);
        assert_eq!(runs.len(), 1);
        let run = &runs[0];
        assert_eq!((run.reads, run.searches, run.commands), (1, 2, 1));
        assert_eq!(run.worked.as_deref(), Some("2m 32s"));
        assert_eq!(
            run.text,
            "Worked 2m 32s · read 1 file, 2 searches, 1 command"
        );
        // Under 5 s: no worked time.
        let items = vec![
            step_tool("read", ToolStatus::Ok, Some(100_000)),
            step_tool("grep", ToolStatus::Ok, Some(101_000)),
            step_tool("bash", ToolStatus::Ok, Some(102_000)),
        ];
        let run = &agent_step_runs(&items, false)[0];
        assert_eq!(run.worked, None);
        assert_eq!(run.text, "read 1 file, 1 search, 1 command");
    }

    /// Window dock task STEP 4: a run at the end of a turn that is still
    /// running is not grouped; the same run groups once the turn ends. A
    /// run that ended earlier still groups while the turn runs.
    #[test]
    fn a_running_turn_does_not_group_its_end_run() {
        let items = vec![
            step_item(ItemKind::Reasoning),
            step_tool("read", ToolStatus::Ok, None),
            step_tool("read", ToolStatus::Ok, None),
        ];
        assert!(
            agent_step_runs(&items, true).is_empty(),
            "the running turn's end run is not grouped"
        );
        assert_eq!(agent_step_runs(&items, false).len(), 1);
        // A run that ended before the turn's end still groups while running.
        let mut items = items;
        items.push(step_item(ItemKind::AssistantText));
        assert_eq!(agent_step_runs(&items, true).len(), 1);
    }

    /// Window dock task STEP 4: a saved session folds — events carry their
    /// times, the rows take them, and the run groups with its worked time
    /// from the first item to the last result.
    #[test]
    fn a_saved_session_folds_grouped_steps() {
        let mut st = ChatState::new("");
        let event = |millis: u64, ty: &str, data: Value| {
            json!({ "type": ty, "seq": 1, "time": millis, "data": data })
        };
        st.apply(AppMsg::Event(event(
            0,
            "user/message",
            json!({ "turn": 1, "step": 1, "source": { "kind": "user" },
                    "content": [ { "type": "text", "text": "work" } ] }),
        )));
        st.apply(AppMsg::Event(event(
            1_000,
            "assistant/message",
            json!({ "turn": 1, "step": 1, "message": { "role": "assistant",
                    "content": [ { "type": "reasoning", "text": "Let me look." } ] } }),
        )));
        // Three calls, the last one's result 4m 12s after the first item.
        for (call_ms, result_ms, call_id, name) in [
            (2_000, 2_500, "c1", "read"),
            (100_000, 100_500, "c2", "grep"),
            (252_500, 253_000, "c3", "bash"),
        ] {
            st.apply(AppMsg::Event(event(
                call_ms,
                "tool/call",
                json!({ "turn": 1, "step": 1, "callId": call_id, "name": name,
                        "arguments": {} }),
            )));
            st.apply(AppMsg::Event(event(
                result_ms,
                "tool/result",
                json!({ "turn": 1, "step": 1, "message": { "role": "tool",
                        "toolCallId": call_id, "isError": false,
                        "content": [ { "type": "text", "text": "ok" } ] } }),
            )));
        }
        // The rows took their event times; the tool rows the last result's.
        assert_eq!(st.items[1].time, Some(1_000), "the reasoning row");
        assert_eq!(st.items[2].time, Some(2_500), "the first result");
        assert_eq!(st.items[4].time, Some(253_000), "the last result");
        let runs = agent_step_runs(&st.items, st.turn_running());
        assert_eq!(runs.len(), 1, "the three calls group: {:?}", runs);
        let run = &runs[0];
        assert_eq!(run.start, 1, "the run starts at the reasoning row");
        assert_eq!(run.len, 4);
        assert_eq!(run.worked.as_deref(), Some("4m 12s"));
        assert_eq!(
            run.text,
            "Worked 4m 12s · read 1 file, 1 search, 1 command"
        );
    }

    /// Window dock task STEP 4: the open state lives on the session, keyed
    /// by the run's start — a click opens, another closes, and new messages
    /// leave the mark where it is.
    #[test]
    fn open_and_close_survive_new_messages() {
        let mut st = ChatState::new("");
        st.items.push(step_item(ItemKind::Reasoning));
        st.items.push(step_tool("read", ToolStatus::Ok, None));
        st.items.push(step_tool("read", ToolStatus::Ok, None));
        let runs = agent_step_runs(&st.items, false);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].start, 0);
        assert!(!st.step_run_open(0), "a run starts closed");
        assert!(st.toggle_step_run(0), "a click opens it");
        assert!(st.step_run_open(0));
        // New messages leave the mark where it is.
        st.items.push(step_item(ItemKind::AssistantText));
        st.items.push(step_tool("grep", ToolStatus::Ok, None));
        st.items.push(step_tool("grep", ToolStatus::Ok, None));
        st.items.push(step_tool("grep", ToolStatus::Ok, None));
        assert!(
            st.step_run_open(0),
            "the open run survived the new messages"
        );
        let runs = agent_step_runs(&st.items, false);
        assert_eq!(runs.len(), 2);
        assert!(!st.step_run_open(runs[1].start), "the new run starts closed");
        // A second click closes it.
        assert!(!st.toggle_step_run(0));
        assert!(!st.step_run_open(0));
    }
}
