//! Target search and envp ordering (spawn-runner.ts execLinuxTarget,
//! linux-execve.ts envp build). The actual execve lives in main.rs; this module
//! is the pure decision logic, testable with an injected attempt closure.

use crate::error::errno_code;

pub const DEFAULT_PATH: &str = "/usr/bin:/bin";

/// One failed exec attempt, classified the way spawn-runner.ts:163-171 does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// EACCES: remember the first one and keep searching.
    Permission,
    /// ENOENT/ENOTDIR: keep searching.
    Skip,
    /// Any other code: stop the search immediately.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecFailure {
    pub code: &'static str,
    pub kind: FailureKind,
}

impl ExecFailure {
    pub fn from_errno(errno: i32) -> Self {
        let code = errno_code(errno);
        let kind = match code {
            "EACCES" => FailureKind::Permission,
            "ENOENT" | "ENOTDIR" => FailureKind::Skip,
            _ => FailureKind::Other,
        };
        ExecFailure { code, kind }
    }

    /// linuxPathNotFoundError: bare-name search ended with nothing better.
    pub fn path_not_found() -> Self {
        ExecFailure {
            code: "ENOENT",
            kind: FailureKind::Other,
        }
    }
}

/// Candidate paths for a bare program name (spawn-runner.ts:154-160): split
/// PATH on ':', join each directory to the post-chdir cwd (relative entries)
/// or use it directly (absolute entries), then append the program with exactly
/// one '/' separator. An empty PATH entry yields cwd + '/' + program.
pub fn path_candidates(cwd: &str, path_value: &str, program: &str) -> Vec<String> {
    let mut out = Vec::new();
    for directory in path_value.split(':') {
        let root = if directory.starts_with('/') {
            directory.to_string()
        } else if cwd.ends_with('/') {
            format!("{cwd}{directory}")
        } else {
            format!("{cwd}/{directory}")
        };
        let candidate = if root.ends_with('/') {
            format!("{root}{program}")
        } else {
            format!("{root}/{program}")
        };
        out.push(candidate);
    }
    out
}

/// execLinuxTarget decision core. `attempt` tries one candidate file; in
/// production it never returns Ok (execve replaces the image) but tests use it
/// to observe search order. `path_value` None means no PATH key in the request
/// env, which falls back to DEFAULT_PATH (spawn-runner.ts:153).
pub fn exec_linux_target<F>(
    program: &str,
    path_value: Option<&str>,
    cwd: &str,
    mut attempt: F,
) -> Result<(), ExecFailure>
where
    F: FnMut(&str) -> Result<(), ExecFailure>,
{
    if program.contains('/') {
        // Direct path: errors propagate with their exact code (spawn-runner.ts:152).
        return attempt(program);
    }
    let path = path_value.unwrap_or(DEFAULT_PATH);
    let mut remembered: Option<ExecFailure> = None;
    for candidate in path_candidates(cwd, path, program) {
        match attempt(&candidate) {
            Ok(()) => return Ok(()),
            Err(failure) => match failure.kind {
                FailureKind::Permission => {
                    if remembered.is_none() {
                        remembered = Some(failure);
                    }
                }
                FailureKind::Skip => {}
                FailureKind::Other => return Err(failure),
            },
        }
    }
    // throw permissionFailure ?? linuxPathNotFoundError(program) (:172)
    Err(remembered.unwrap_or_else(ExecFailure::path_not_found))
}

/// V8 object key order for the envp: canonical uint32 array-index keys first,
/// ascending, then the remaining keys in document order (linux-execve.ts uses
/// Object.entries(env), which iterates in V8's key order, not insertion order).
pub fn envp_order(env: &[(String, String)]) -> Vec<usize> {
    let mut is_index = vec![false; env.len()];
    let mut indexed: Vec<(u32, usize)> = Vec::new();
    for (i, (key, _)) in env.iter().enumerate() {
        if let Some(idx) = canonical_array_index(key) {
            is_index[i] = true;
            indexed.push((idx, i));
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    let mut order: Vec<usize> = indexed.into_iter().map(|(_, i)| i).collect();
    for (i, is_it) in is_index.iter().enumerate() {
        if !*is_it {
            order.push(i);
        }
    }
    order
}

/// Canonical array index: "0" or [1-9][0-9]* with value <= 2^32 - 2 (V8's
/// maximum array index; "4294967295" is a string key, not an index).
fn canonical_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u32 = key.parse().ok()?;
    if value > 4_294_967_294 {
        return None;
    }
    Some(value)
}
