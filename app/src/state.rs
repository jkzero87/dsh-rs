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
use std::collections::HashMap;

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
    /// Plain-language access the tool asks for ("outside the sandbox").
    pub access: String,
    /// The model's justification, verbatim.
    pub justification: String,
    /// The judge rule that deferred the call, e.g. `defer.sensitive-path`.
    pub rule: String,
    /// The session folder the call runs in.
    pub folder: String,
    pub status: ApprovalStatus,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: ItemKind,
    pub text: String,
    pub tool: Option<ToolInfo>,
    /// Reasoning rows start collapsed; the UI flips this on click.
    pub open: bool,
    /// Set on [`ItemKind::Approval`] rows; `None` everywhere else.
    pub approval: Option<ApprovalInfo>,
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
    /// Rows whose approval status changed (a pending card was cancelled).
    pub approvals_changed: Vec<usize>,
    pub status_changed: bool,
    pub error_changed: bool,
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
    /// Nothing renderable (`kind: "tool"` carries no text in this UI; tool
    /// rows come from `tool/call` events), or a frame before anything exists.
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
    /// Server process died (stdout EOF): show the error, never close silently.
    Died { reason: String },
}

pub struct ChatState {
    pub items: Vec<Item>,
    pub status: Status,
    pub error: Option<String>,
    /// Last stderr lines of the server process, for the death banner.
    pub stderr_tail: Vec<String>,
    /// Session folder: tool rows show `file_path` relative to it.
    cwd: String,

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
        }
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
            AppMsg::Died { reason } => {
                self.error = Some(reason);
                self.status = Status::Idle;
                self.turn_active = false;
                ch.status_changed = true;
                ch.error_changed = true;
                // A dead server can never answer: every pending card ends.
                self.cancel_pending_approvals(&mut ch);
            }
        }
        ch
    }

    /// Apply one `session.delta` frame. Returns the item-list change plus
    /// the render effect (text to push, rows created, text cleared).
    pub fn apply_delta(&mut self, step: u64, kind: &str, text: &str) -> (Changes, DeltaEffect) {
        let mut ch = Changes::default();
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
                        self.items.push(Item {
                            kind: ItemKind::AssistantText,
                            text: String::new(),
                            tool: None,
                            open: false,
                            approval: None,
                        });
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
                        self.items.push(Item {
                            kind: ItemKind::Reasoning,
                            text: String::new(),
                            tool: None,
                            open: false,
                            approval: None,
                        });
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
            // `tool` deltas stream tool-call progress; this UI renders tool
            // rows from `tool/call` events, so there is nothing to draw.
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
        let data = env.get("data").cloned().unwrap_or(Value::Null);
        match ty {
            "turn/start" => self.turn_active = true,
            "turn/end" => {
                self.turn_active = false;
                // The turn is over: anything still waiting for an answer
                // (interrupt, end, error) ends as cancelled (piece 10).
                self.cancel_pending_approvals(ch);
                let kind = data
                    .get("reason")
                    .and_then(|r| r.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                // The muted end-of-turn line (Juan 2026-12-18). The wire kinds
                // come from session_log.rs `turn_end`: dsh's `completed`,
                // `max-tokens` and `error` (with `error.message`), dsh-rs's
                // own `step-limit`, and `aborted` for `session/interrupt`.
                // `completed` needs no line: the finished reply is visible.
                let text = match kind {
                    "aborted" | "interrupted" => Some("stopped".to_string()),
                    "max-tokens" => Some("token limit".to_string()),
                    "step-limit" => Some("step limit".to_string()),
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
            }
            "user/message" => {
                let text = join_content(data.get("content"));
                if !text.is_empty() {
                    self.push_item(
                        Item {
                            kind: ItemKind::User,
                            text,
                            tool: None,
                            open: false,
                            approval: None,
                        },
                        ch,
                    );
                }
            }
            "assistant/message" => self.finalize_assistant(&data, ch),
            "tool/call" => {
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
                let idx = self.items.len();
                self.items.push(Item {
                    kind: ItemKind::ToolCall,
                    text: String::new(),
                    tool: Some(ToolInfo {
                        name,
                        args,
                        status: ToolStatus::Running,
                    }),
                    open: false,
                    approval: None,
                });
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
                    if let Some(tool) = &mut self.items[idx].tool {
                        tool.status = if is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Ok
                        };
                        ch.tools_changed.push(idx);
                    }
                }
            }
            "compaction/start" => {
                self.status = Status::Compacting;
                ch.status_changed = true;
            }
            "compaction/end" => {
                self.status = if self.turn_active {
                    Status::Running
                } else {
                    Status::Idle
                };
                ch.status_changed = true;
            }
            // Everything else (request headers, step/end, approval/* session
            // events) has no row in this step's UI: the approval card comes
            // from the `approval/request` JSON-RPC request itself, not from
            // the `approval/asked` event.
            _ => {}
        }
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

    fn push_item(&mut self, item: Item, ch: &mut Changes) {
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
        let idx = self.items.len();
        self.items.push(Item {
            kind: ItemKind::Approval,
            text: String::new(),
            tool: None,
            open: false,
            approval: Some(ApprovalInfo {
                request_id: id,
                tool: str_field("toolName"),
                target: escape_display(&str_field("target")),
                access: access_phrase(&mode),
                justification: str_field("justification"),
                rule: str_field("rule"),
                folder,
                status: ApprovalStatus::Pending,
            }),
        });
        self.approvals.insert(id, idx);
        ch.appended += 1;
        ch.approval_shown = true;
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
    let path = std::path::Path::new(path);
    if !cwd.is_empty() {
        if let Ok(relative) = path.strip_prefix(cwd) {
            return relative.to_string_lossy().into_owned();
        }
    }
    path.to_string_lossy().into_owned()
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
                    state.apply_delta(step, &kind, &text);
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
                json!({ "turn": 1, "step": 1, "content": [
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
                json!({ "turn": 1, "step": 1, "content": [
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

    #[test]
    fn reset_clears_partial_text() {
        let mut st = ChatState::new("");
        st.apply(AppMsg::Event(env(
            "step/start",
            json!({ "turn": 1, "step": 1 }),
        )));
        st.apply_delta(1, "text", "abc");
        let (ch, effect) = st.apply_delta(1, "reset", "");
        assert!(matches!(effect, DeltaEffect::Reset { .. }));
        assert_eq!(ch.cleared.len(), 1);
        assert_eq!(st.items[0].text, "");
        st.apply_delta(1, "text", "xyz");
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
        st.apply_delta(1, "text", "part");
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
            json!({ "turn": 1, "step": 1, "content": [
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
        assert_eq!(st.items[1].text, "token limit");
        st.apply(end("step-limit"));
        assert_eq!(st.items[2].text, "step limit");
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
        let (ch, effect) = st.apply_delta(1, "text", "a");
        assert_eq!(ch.appended, 1);
        assert!(matches!(effect, DeltaEffect::Text { created: true, .. }));
        let (ch, effect) = st.apply_delta(1, "text", "b");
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
}
