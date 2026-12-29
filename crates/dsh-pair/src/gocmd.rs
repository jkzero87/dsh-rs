//! gocmd — the `go` subcommand: the goal planned and run without stopping,
//! over the wire of [`crate::wire`]. [`cmd`] is the subcommand;
//! [`build_final_text`] is the end text of the run, from the plan, the
//! summary of [`crate::pair::run`], the checks, the minutes and the reason
//! when it stopped; [`go_home`] is the home folder the run works in.

/// The `go` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    todo!()
}

/// The end text of the run: from the plan and the summary of
/// [`crate::pair::run`], the check commands that ran, the minutes it took,
/// and the reason when it stopped (None when it ran to its end).
pub fn build_final_text(
    plan: &crate::plan::Plan,
    summary: &crate::pair::Summary,
    checks: &[String],
    minutes: f64,
    stopped: &Option<String>,
) -> String {
    todo!()
}

/// The home folder `go` works in: `explicit` when it is given, else the
/// default home of `home_env` ($HOME), as [`crate::defaults::default_home`].
/// `exe` (the running program) and `repo` (the repo) are the other inputs
/// the subcommand carries to it. Err when no home can be found.
pub fn go_home(
    home_env: Option<String>,
    exe: &std::path::Path,
    repo: &std::path::Path,
    explicit: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    todo!()
}