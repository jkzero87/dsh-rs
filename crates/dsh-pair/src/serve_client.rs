//! serve_client — one step through `dsh-rs serve`: the server (`bin`) is
//! spawned with the working directory, the model URL and the session root
//! of [`ServeStep`], the task goes to it as the prompt, and its frames are
//! relayed to `on_frame` and its approval requests to `on_approval` until
//! the turn ends. The text the step ends with is the Ok; an Err names the
//! fault (a spawn failure, a non-zero exit, the limit, a broken wire).

/// One step through `dsh-rs serve`: the binary, the working directory, the
/// model URL, the session root, and the time limit of the step (None waits
/// with no time bound), as [`crate::step::agent_step`] takes its limit.
pub struct ServeStep {
    pub bin: std::path::PathBuf,
    pub cwd: std::path::PathBuf,
    pub url: String,
    pub sessions_dir: std::path::PathBuf,
    pub limit: Option<std::time::Duration>,
}

/// Runs one step: sends `task` as the prompt of the session and relays
/// every frame to `on_frame` (the agent, the task it is about — null while
/// planning — and the frame JSON) and every approval request to
/// `on_approval`, whose answer is the JSON sent back. Ok carries the text
/// the step ends with; Err names the fault.
pub fn serve_step(
    step: &ServeStep,
    task: &str,
    on_frame: &dyn Fn(&str, Option<usize>, &serde_json::Value),
    on_approval: &dyn Fn(&serde_json::Value) -> serde_json::Value,
) -> Result<String, String> {
    todo!()
}