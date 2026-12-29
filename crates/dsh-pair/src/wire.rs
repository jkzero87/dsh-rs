//! wire — the JSON-lines wire `dsh-pair go` speaks to its two agents: one
//! compact JSON object per line, in each direction. The Out frames are
//! `plan` (the plan JSON itself), `step` (one step line), `frame` (one
//! frame of an agent, verbatim) and `final` (the end text); the only In
//! frame is `approval` (the answer to an approval request). On the wire
//! `agent` is `"A"` or `"B"`, `task` is a number or null while planning,
//! and `started` is a bool. [`out_line_json`] builds the JSON of an Out
//! frame; [`parse_in_line`] reads one In frame from a line of text.

/// One Out frame of the wire.
pub enum OutLine {
    /// The plan: the plan JSON itself, as [`crate::plan::Plan::parse`]
    /// reads it.
    Plan(serde_json::Value),
    /// One step line: the agent that does the step (`"A"` or `"B"`), the
    /// task id, its title, the word of the step (`write`, `review`,
    /// `fix`, `join`, as [`crate::pair::What::word`] gives) and whether
    /// the step started or ended.
    Step {
        agent: &'static str,
        task: usize,
        title: String,
        step: &'static str,
        started: bool,
    },
    /// One frame of an agent, verbatim: the agent, the task it is about
    /// (null while planning), and the frame JSON as it came.
    Frame {
        agent: &'static str,
        task: Option<usize>,
        frame: serde_json::Value,
    },
    /// The end of the run: whether it is ok, and the final text.
    Final { ok: bool, text: String },
}

/// The JSON of one Out frame, one compact object.
pub fn out_line_json(line: &OutLine) -> serde_json::Value {
    todo!()
}

/// One In frame of the wire.
pub enum InLine {
    /// The answer to an approval request: the agent that asked, the id of
    /// the request as it was sent, and the outcome.
    Approval {
        agent: String,
        id: serde_json::Value,
        outcome: String,
    },
}

/// Reads one In frame from one line of text: the frame, or an Err naming
/// the fault (bad JSON, a missing or unknown field, a wrong type).
pub fn parse_in_line(text: &str) -> Result<InLine, String> {
    todo!()
}