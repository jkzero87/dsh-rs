//! Fast judge entry point (piece 3c).
//!
//! `judge_fast` is the Rust-shaped replacement for `crate::judge`: same
//! decisions, but built for the shape of the real call — one raw arguments
//! string in, one borrowed verdict out.
//!
//! Design:
//!   - Parse arguments once with `crate::fast::args::parse_fast_args` (borrowed
//!     scan, no `serde_json::Value` tree).
//!   - Check the escalation reason with a plain-capture regex + manual
//!     lookahead (avoids fancy-regex).
//!   - For bash, delegate to `crate::fast::bash::dangerous_bash_rule_fast`
//!     (RegexSet + pre-filters + token-based checks).
//!   - For path tools (write/edit/read/apply_patch), check sensitive paths
//!     with `crate::rules::is_sensitive_path` and `patch_file_paths`.
//!   - Return a `FastVerdict` with a `RuleId` (u16 discriminant, no String on
//!     the hot path).
//!
//! The decision order mirrors `decideRequest` in index.js:70-125 exactly:
//!   1. run_as_root → defer.always-user-tool
//!   2. bash: parse command → defer.arguments-unresolvable if missing/malformed
//!   3. bash: check dangerous rules → defer.bash.* if matched
//!   4. escalation check (all tools): parse mode from reason
//!   5. path tools: check sensitive paths → defer.sensitive-path
//!   6. escalation-inside-home checks (bash/path tools with valid escalation)
//!   7. allowed-once tools: defer.arguments-unresolvable if paths unresolvable
//!   8. allow.{tool} for allowed-once tools
//!   9. defer.unknown-tool for everything else

use crate::fast::args::parse_fast_args;
use crate::fast::bash::dangerous_bash_rule_fast;
use crate::fast::{FastVerdict, RuleId};
use crate::fast::judge_escalation::judge_bash_escalation_fast;
use crate::fast::sensitive::{is_sensitive_path_fast, patch_file_paths_fast};
use crate::fast::paths::{is_inside_home, is_outside_home, resolve_path_cow};
use crate::rules::{
    ALWAYS_USER_TOOLS, ALLOW_ONCE_TOOLS, PATH_TOOLS, USER_ESCALATION_MODE,
};
use regex::Regex;
use std::sync::LazyLock;
use std::borrow::Cow;

/// Escalation reason regex: plain capture, no lookahead (manual check below).
static RE_ESCALATION_REASON_FAST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^escalate sandbox to ([a-z\-]+)").unwrap()
});

/// Parse the escalation mode from a reason string. Returns `None` when the
/// reason is not a sandbox escalation ask. Mirrors `escalationMode` in
/// rules.js:159-162, using a plain-capture regex + manual lookahead check
/// (the character after the mode must be JS whitespace, `:`, or end-of-string).
pub fn escalation_mode_fast(reason: Option<&str>) -> Option<&str> {
    let reason = reason?;
    let caps = RE_ESCALATION_REASON_FAST.captures(reason)?;
    let mode = caps.get(1)?;
    let after = &reason[mode.end()..];
    // Manual lookahead: next char must be JS_WS, ':', or end.
    match after.chars().next() {
        None => Some(mode.as_str()),
        Some(':') => Some(mode.as_str()),
        Some(c) if is_js_whitespace(c) => Some(mode.as_str()),
        Some(_) => None,
    }
}

/// Check if a char is JS whitespace (rules.js:136 `JS_WS`).
fn is_js_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{a0}' | '\u{feff}')
        || matches!(c as u32, 0x1680 | 0x2000 | 0x2001 | 0x2002 | 0x2003 | 0x2004 | 0x2005 | 0x2006 | 0x2007 | 0x2008 | 0x2009 | 0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000)
}

/// The fast judge entry point: same decisions as `crate::judge`, built for the
/// shape of the real call.
///
/// # Arguments
/// * `tool_name` — the tool being called (e.g., "bash", "write", "read")
/// * `raw_args` — the raw arguments JSON string (None when the request carried
///   no arguments)
/// * `reason` — the approval reason (may contain an escalation ask)
/// * `cwd` — the session working directory (for resolving relative paths)
/// * `home` — the user's home directory
///
/// # Returns
/// A `FastVerdict` with the rule id that fired.
pub fn judge_fast(
    tool_name: &str,
    raw_args: Option<&str>,
    reason: Option<&str>,
    cwd: Option<&str>,
    home: &str,
) -> FastVerdict {
    // 1. run_as_root always defers.
    if ALWAYS_USER_TOOLS.contains(&tool_name) {
        return FastVerdict::new(RuleId::DeferAlwaysUserTool);
    }

    // 2. Parse arguments once.
    let args = parse_fast_args(raw_args);

    // 3. Bash: parse command and check dangerous rules.
    if tool_name == "bash" {
        let Some(command) = args.command.as_deref() else {
            return FastVerdict::new(RuleId::DeferArgumentsUnresolvable);
        };
        if let Some(rule) = dangerous_bash_rule_fast(command, home) {
            return FastVerdict::new(rule);
        }
    }

    // 4. Sensitive paths (step 1c in JS: before escalation check).
    if PATH_TOOLS.contains(&tool_name) {
        if let Some(paths) = target_paths_fast(tool_name, &args, home) {
            if paths.iter().any(|p| is_sensitive_path_fast(p, home)) {
                return FastVerdict::new(RuleId::DeferSensitivePath);
            }
        }
    }

    // 5. Escalation check (all tools, step 1d/2 in JS).
    let escalation_mode = escalation_mode_fast(reason);
    if let Some(mode) = escalation_mode {
        if mode != USER_ESCALATION_MODE {
            return FastVerdict::new(RuleId::DeferEscalationMode);
        }
        // Valid escalation to danger-full-access.
        if tool_name == "bash" {
            let command = args.command.as_deref().unwrap_or("");
            // judge_bash_escalation checks the command's targets against home.
            match judge_bash_escalation_fast(command, cwd, home) {
                Ok(()) => return FastVerdict::new(RuleId::AllowBashEscalationInsideHome),
                Err(rule_str) => {
                    // Map the error rule string to the corresponding RuleId.
                    let rule = match rule_str {
                        "defer.bash-unparseable" => RuleId::DeferBashUnparseable,
                        "defer.escalation-target-unknown" => RuleId::DeferEscalationTargetUnknown,
                        "defer.bash.sensitive-path" => RuleId::DeferBashSensitivePath,
                        "defer.escalation-outside-home" => RuleId::DeferEscalationOutsideHome,
                        _ => unreachable!("unknown judge_bash_escalation error: {}", rule_str),
                    };
                    return FastVerdict::new(rule);
                }
            }
        } else if let Some(paths) = target_paths_fast(tool_name, &args, home) {
            // Resolve before the containment checks, exactly like the literal
            // judge: isInsideHome/isOutsideHome resolve each target first
            // (`~` expansion, `.`/`..` normalization). A raw prefix match
            // would call `/home/x/../../etc/y` inside home; an unresolvable
            // relative target is neither inside nor outside → target-unknown.
            let resolved: Vec<Option<Cow<str>>> =
                paths.iter().map(|p| resolve_path_cow(p, home)).collect();
            if resolved
                .iter()
                .all(|r| r.as_deref().is_some_and(|r| is_inside_home(r, home)))
            {
                return FastVerdict::new(RuleId::AllowEscalationInsideHome);
            } else if resolved
                .iter()
                .any(|r| r.as_deref().is_some_and(|r| is_outside_home(r, home)))
            {
                return FastVerdict::new(RuleId::DeferEscalationOutsideHome);
            } else {
                return FastVerdict::new(RuleId::DeferEscalationTargetUnknown);
            }
        } else {
            return FastVerdict::new(RuleId::DeferEscalationTargetUnknown);
        }
    }

    // 6. Allowed-once tools: check if paths are resolvable.
    if ALLOW_ONCE_TOOLS.contains(&tool_name) {
        if PATH_TOOLS.contains(&tool_name) {
            // Mirror target_paths_of: write/edit/read need a non-empty
            // file_path; apply_patch needs an input carrying at least one
            // non-empty Add/Update/Delete/Move header. A relative path is
            // still a target (not "unresolvable"); missing/empty is not.
            let has_paths = target_paths_fast(tool_name, &args, home).is_some();
            if !has_paths {
                return FastVerdict::new(RuleId::DeferArgumentsUnresolvable);
            }
        }
        // Allow the tool.
        let rule = match tool_name {
            "write" => RuleId::AllowWrite,
            "edit" => RuleId::AllowEdit,
            "apply_patch" => RuleId::AllowApplyPatch,
            "read" => RuleId::AllowRead,
            "grep" => RuleId::AllowGrep,
            "glob" => RuleId::AllowGlob,
            "web_fetch" => RuleId::AllowWebFetch,
            "web_search" => RuleId::AllowWebSearch,
            "bash" => RuleId::AllowBash,
            _ => unreachable!(),
        };
        return FastVerdict::new(rule);
    }

    // 7. Unknown tool.
    FastVerdict::new(RuleId::DeferUnknownTool)
}

/// Extract target paths for path tools (write/edit/read/apply_patch).
/// Returns `None` when paths are unresolvable.
fn target_paths_fast<'a>(
    tool_name: &str,
    args: &'a crate::fast::args::FastArgs<'a>,
    _home: &'a str,
) -> Option<Vec<&'a str>> {
    match tool_name {
        "write" | "edit" | "read" => {
            // target_paths_of (lib.rs): an empty file_path names no target.
            let p = args.file_path.as_deref()?;
            if p.is_empty() {
                return None;
            }
            Some(vec![p])
        }
        "apply_patch" => {
            let input = args.input.as_deref()?;
            let paths = patch_file_paths_fast(input)?;
            Some(paths)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_as_root_defers() {
        let v = judge_fast("run_as_root", None, None, None, "/home/test");
        assert_eq!(v.rule, RuleId::DeferAlwaysUserTool);
        assert_eq!(v.decision(), "no-decision");
    }

    #[test]
    fn safe_bash_allows() {
        let v = judge_fast("bash", Some(r#"{"command":"ls -la"}"#), None, None, "/home/test");
        assert_eq!(v.rule, RuleId::AllowBash);
        assert_eq!(v.decision(), "allowed-once");
    }

    #[test]
    fn dangerous_bash_defers() {
        let v = judge_fast(
            "bash",
            Some(r#"{"command":"rm -rf /tmp/test"}"#),
            None,
            None,
            "/home/test",
        );
        assert_eq!(v.rule, RuleId::DeferBashRmRecursiveForce);
        assert_eq!(v.decision(), "no-decision");
    }

    #[test]
    fn unknown_tool_defers() {
        let v = judge_fast("unknown_tool", None, None, None, "/home/test");
        assert_eq!(v.rule, RuleId::DeferUnknownTool);
    }

    #[test]
    fn escalation_mode_parsing() {
        assert_eq!(escalation_mode_fast(Some("escalate sandbox to danger-full-access: ...")), Some("danger-full-access"));
        assert_eq!(escalation_mode_fast(Some("escalate sandbox to readonly: ...")), Some("readonly"));
        assert_eq!(escalation_mode_fast(Some("not an escalation")), None);
        assert_eq!(escalation_mode_fast(None), None);
    }
}

#[cfg(test)]
mod relative_path_tests {
    use super::*;

    #[test]
    fn read_with_relative_path_allows() {
        // JS targetPathsOf returns [args.file_path] for any non-empty string,
        // including relative paths. The judge then checks isSensitivePath,
        // which for relative paths checks basename only (no resolution).
        // So a relative path is NOT "unresolvable" — it is allowed.
        let v = judge_fast(
            "read",
            Some(r#"{"file_path":"plugin/dsh-biblioteca-cue/lib/cue.js"}"#),
            None,
            Some("/home/jkzero/test"),
            "/home/jkzero",
        );
        assert_eq!(v.rule, RuleId::AllowRead);
        assert_eq!(v.decision(), "allowed-once");
    }
}
