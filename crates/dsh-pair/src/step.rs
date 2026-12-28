//! step — one agent process: one step of the work, killed with its group.

use std::path::Path;
use std::time::Duration;

/// One agent step: `bin exec --cwd cwd --effort high --base-url url task`,
/// the task as the last argument, in its own process group. Ok(text) only
/// when the exit code is 0; text is stdout.
pub fn agent_step(
    _bin: &Path,
    _cwd: &Path,
    _url: &str,
    _task: &str,
    _limit: Option<Duration>,
) -> Result<String, String> {
    todo!()
}
