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
mod tests;
