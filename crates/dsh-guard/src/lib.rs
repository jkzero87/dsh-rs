//! dsh-guard — the Rust port of the dsh-auto-approve judge.
//!
//! Source of truth: `~/local-llm-lab/plugins/dsh-auto-approve` (read-only).
//! [`judge`] is the port of `decideRequest` (lib/index.js:60): a pure function
//! over one approval request. It returns the exact rule strings the JS judge
//! logs (`allow.write`, `defer.bash.sensitive-path`, …); `Verdict::decision`
//! maps them to the JS outcomes (`allowed-once` / `no-decision`).
//!
//! What lives here vs the caller (piece 3b): the JS listener resolves a tool
//! call's arguments and session cwd from the session log and parses the
//! escalation `reason` with [`escalation_mode`]; this crate takes the resolved
//! values in [`Request`]. `Request::arguments` is the parsed arguments object
//! — `serde_json::Value::Null` stands for "unresolvable" (the JS `undefined`).
//! One documented divergence: JS `decideRequest` throws a TypeError on literal
//! `null` arguments (caught by the listener as `error.internal`); here Null is
//! treated as unresolvable → `defer.arguments-unresolvable`. No real tool call
//! carries `null` arguments.

pub mod driver;
pub mod fast;
pub mod posix_path;
pub mod rules;

// The wasm32 C ABI (piece 3b): compiled only for the wasm target, so the
// host build keeps the pure-Rust API and `cargo test` is unaffected.
#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(test)]
mod tests;

use rules::{
    ALLOW_ONCE_TOOLS, ALWAYS_USER_TOOLS, PATH_TOOLS, USER_ESCALATION_MODE, dangerous_bash_rule,
    is_inside_home, is_outside_home, is_sensitive_path, judge_bash_escalation, patch_file_paths,
};

/// The rule id logged when a request cannot be judged because arguments are
/// missing or unparseable (index.js:45).
pub const DEFER_NO_ARGUMENTS: &str = "defer.arguments-unresolvable";

/// One approval request, resolved the way the JS listener resolves it.
#[derive(Clone, Debug)]
pub struct Request {
    /// The tool being called, e.g. `"bash"`, `"write"`. (req.toolName)
    pub tool_name: String,
    /// The parsed tool-call arguments. `Value::Null` means unresolvable
    /// (JS: `args === undefined` — no callId, no session, no matching
    /// `tool/call` event, or unparseable arguments JSON).
    pub arguments: serde_json::Value,
    /// The escalation target mode parsed from the request reason by
    /// [`escalation_mode`]; `None` = the request is not an escalation ask.
    pub escalation: Option<String>,
    /// The session's working directory, when known (index.js:171).
    pub session_cwd: Option<String>,
    /// $HOME — every path rule is judged against it.
    pub home_dir: String,
}

/// The judge's answer: `Allow` claims the ask (`allowed-once`), `Defer`
/// delegates it to the user (`no-decision`). `rule` is the exact string the
/// JS judge logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allow { rule: String },
    Defer { rule: String },
}

impl Verdict {
    /// The JS listener outcome this verdict maps to (index.js:255-256).
    pub fn decision(&self) -> &'static str {
        match self {
            Verdict::Allow { .. } => "allowed-once",
            Verdict::Defer { .. } => "no-decision",
        }
    }

    /// The logged rule id.
    pub fn rule(&self) -> &str {
        match self {
            Verdict::Allow { rule } => rule,
            Verdict::Defer { rule } => rule,
        }
    }

    /// Convenience constructors.
    pub fn allow(rule: impl Into<String>) -> Verdict {
        Verdict::Allow { rule: rule.into() }
    }
    pub fn defer(rule: impl Into<String>) -> Verdict {
        Verdict::Defer { rule: rule.into() }
    }
}

/// The target paths a file tool's arguments name, or None for other tools.
/// (index.js:193 targetPathsOf)
///
/// Public so the wasm32 C ABI module (piece 3b) can rebuild the `target`
/// string exactly like index.js:63-66 does.
pub fn target_paths_of(tool_name: &str, args: &serde_json::Value) -> Option<Vec<String>> {
    if !args.is_object() {
        return None;
    }
    match tool_name {
        "write" | "edit" | "read" => {
            let file_path = args.get("file_path")?.as_str()?;
            if file_path.is_empty() {
                None
            } else {
                Some(vec![file_path.to_string()])
            }
        }
        "apply_patch" => {
            let input = args.get("input")?.as_str()?;
            patch_file_paths(input)
        }
        _ => None,
    }
}

/// Decide one approval request. The port of `decideRequest`
/// (lib/index.js:60-132), same order, same rule strings.
pub fn judge(req: &Request) -> Verdict {
    let home = req.home_dir.as_str();
    let args = &req.arguments;
    let unresolvable = args.is_null(); // JS: args === undefined.
    let paths = if unresolvable { None } else { target_paths_of(&req.tool_name, args) };
    // The command, when the arguments carry one as a string (index.js:65).
    // JS reads `args.command` for every tool; Null arguments would throw there
    // (module doc), here they read as absent.
    let command = if unresolvable {
        None
    } else {
        args.get("command").and_then(serde_json::Value::as_str)
    };

    // 1a. Tools that always stay with the user. (index.js:69)
    if ALWAYS_USER_TOOLS.contains(&req.tool_name.as_str()) {
        return Verdict::defer("defer.always-user-tool");
    }

    // 1b. Dangerous bash commands (any bash ask, escalation or not). (index.js:74)
    if req.tool_name == "bash" {
        let Some(command) = command else {
            return Verdict::defer(DEFER_NO_ARGUMENTS);
        };
        if let Some(rule) = dangerous_bash_rule(command, home) {
            return Verdict::defer(rule);
        }
    }

    // 1c. Sensitive paths: under a sensitive $HOME directory or a sensitive
    // basename. (index.js:86)
    if let Some(paths) = &paths
        && paths.iter().any(|p| is_sensitive_path(p, home))
    {
        return Verdict::defer("defer.sensitive-path");
    }

    // 1d/2. Sandbox escalations (reason: `escalate sandbox to <mode>: ...`).
    // The mode is parsed by the caller with escalation_mode; None = no ask.
    if let Some(mode) = &req.escalation {
        if mode != USER_ESCALATION_MODE {
            return Verdict::defer("defer.escalation-mode");
        }
        if req.tool_name == "bash" {
            // Bash carries no target paths: the command itself is the target.
            // Dangerous commands never reach here (step 1b). command is Some:
            // step 1b returned for bash without a command already.
            let command = command.unwrap_or_default();
            return match judge_bash_escalation(command, req.session_cwd.as_deref(), home) {
                Ok(()) => Verdict::allow("allow.bash-escalation-inside-home"),
                Err(rule) => Verdict::defer(rule),
            };
        }
        let Some(paths) = &paths else {
            return Verdict::defer("defer.escalation-target-unknown");
        };
        if paths.iter().all(|p| is_inside_home(p, home)) {
            return Verdict::allow("allow.escalation-inside-home");
        }
        if paths.iter().any(|p| is_outside_home(p, home)) {
            return Verdict::defer("defer.escalation-outside-home");
        }
        return Verdict::defer("defer.escalation-target-unknown");
    }

    // 2. Routine tools with no dangerous rule matched. (index.js:121)
    if ALLOW_ONCE_TOOLS.contains(&req.tool_name.as_str()) {
        // File tools whose arguments could not be resolved cannot be checked
        // for sensitive targets; delegate instead of guessing.
        if PATH_TOOLS.contains(&req.tool_name.as_str()) && (unresolvable || paths.is_none()) {
            return Verdict::defer(DEFER_NO_ARGUMENTS);
        }
        return Verdict::allow(format!("allow.{}", req.tool_name));
    }

    // 3. Everything else stays with the user. (index.js:131)
    Verdict::defer("defer.unknown-tool")
}

pub use rules::escalation_mode;