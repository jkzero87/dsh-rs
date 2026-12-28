//! checks — the join checks, run inside the dsh-exec sandbox, not directly.

use std::path::Path;
use std::time::Duration;

use crate::hands::Check;

/// One check command turned into a [`Check`] that runs inside the dsh-exec
/// sandbox: the argv comes from dsh_exec::build_argv with confined true.
pub fn sandbox_check(_home: &Path, _command: &str, _limit: Duration) -> Check {
    todo!()
}
