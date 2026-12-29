//! pairturn — a two-agent turn of a session: the session's goal runs as a
//! pair, the two agents spawned from `bin` in `cwd` over the JSON wire of
//! `dsh-pair`, whose Out frames are mirrored here as [`PairLine`] with
//! owned strings, until the run ends with [`PairOutcome`]. `stop` is the
//! session's interrupt flag: when it is set, the turn ends aborted. The
//! approval asks of the pair go to `on_approval`, which answers them with
//! the JSON of the answer, or None when there is no answerer (the ask
//! fails closed).

/// One pair turn: the agent binary, the working directory, the goal, and
/// the interrupt flag shared with the session.
pub struct PairRun {
    pub bin: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub goal: String,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// How the pair turn ended: whether it is ok, its final text, and whether
/// it was aborted (the interrupt flag was set).
pub struct PairOutcome {
    pub ok: bool,
    pub text: String,
    pub aborted: bool,
}

/// One line of the pair wire as it reaches the turn: the mirror of the
/// wire's Out frames, with owned strings.
pub enum PairLine {
    /// The plan: the plan JSON itself.
    Plan(serde_json::Value),
    /// One step line: the agent (`"A"` or `"B"`), the task id, its title,
    /// the word of the step and whether it started.
    Step {
        agent: String,
        task: usize,
        title: String,
        step: String,
        started: bool,
    },
    /// One frame of an agent, verbatim: the agent, the task it is about
    /// (null while planning), and the frame JSON.
    Frame {
        agent: String,
        task: Option<usize>,
        frame: serde_json::Value,
    },
    /// The end of the run: whether it is ok, and the final text.
    Final { ok: bool, text: String },
}

/// Runs the pair turn of `run`: spawns the two agents and relays every
/// wire line to `on_line`; each approval ask goes to `on_approval` with
/// its JSON and the agent it comes from, and Some(JSON) is the answer sent
/// back (None leaves the ask unanswered, and it fails closed). Ok carries
/// how the turn ended; Err names the fault.
pub fn run_pair_turn(
    run: &PairRun,
    on_line: &mut dyn FnMut(PairLine),
    on_approval: &mut dyn FnMut(&serde_json::Value, &str) -> Option<serde_json::Value>,
) -> Result<PairOutcome, String> {
    todo!()
}