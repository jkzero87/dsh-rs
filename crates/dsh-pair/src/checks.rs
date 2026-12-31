//! checks — the join checks, run inside the dsh-exec sandbox, not directly.

use std::path::Path;
use std::time::Duration;

use dsh_exec::ExecSpec;

use crate::hands::Check;

/// One check command turned into a [`Check`] that runs inside the dsh-exec
/// sandbox: the argv comes from [`dsh_exec::build_argv`] with confined true,
/// the join directory is the working directory and the only writable root,
/// and the environment is the scrubbed parent environment
/// ([`dsh_exec::target_env`]). The unit name is made when this is called; a
/// check may run more than once with the same unit — the scope of an ended
/// run is collected (`--collect`), so the unit can be used again.
pub fn sandbox_check(home: &Path, command: &str, limit: Duration) -> Check {
    let unit = dsh_exec::unit_name()
        .unwrap_or_else(|_| format!("dsh-pair-check-{}", std::process::id()));
    let spec = ExecSpec {
        command: command.to_string(),
        cwd: home.join("join"),
        writable_roots: vec![home.join("join")],
        env: dsh_exec::target_env(std::env::vars()),
        timeout: limit,
        confined: true,
    };
    let args = dsh_exec::build_argv(&spec, &unit);
    Check {
        dir: ".".into(),
        args,
        // A --check value has no paths: it always runs; the callers of the
        // checks file set the paths of their checks.
        paths: Vec::new(),
    }
}