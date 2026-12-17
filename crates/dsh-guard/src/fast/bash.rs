//! Dangerous-bash rule engine for the fast judge (piece 3c).
//!
//! The literal judge (`crate::rules`) checks nine dangerous-bash patterns in a
//! fixed order (rules.js:85-128). The fast judge uses a single `RegexSet` for
//! the eight pure-regex patterns (rm, git-push, git-reset, dd, mkfs,
//! chmod/chown, pipe-to-shell, sudo) plus substring pre-filters to skip the
//! RegexSet when the command cannot match any pattern.
//!
//! Design:
//!   - One `RegexSet` of eight patterns, built once via `LazyLock`.
//!   - `RegexSet::matches` returns a `Vec<bool>`; we map the lowest-index
//!     match (in JS order) to a `RuleId`.
//!   - `rm-recursive-force` and `chmod-chown-R-outside-home` need token
//!     scanning and path checks; we gate them with substring pre-filters
//!     (`command.contains("rm")`, `contains("chmod") || contains("chown")`).
//!   - `git-push-force` and `git-reset-hard` need per-segment pairing (both
//!     patterns on the same segment); we gate with `contains("git")` and only
//!     run the segment loop when the whole-command RegexSet shows both
//!     patterns are present somewhere.
//!   - `sensitive-path` uses `crate::fast::sensitive::command_touches_sensitive_path_fast`
//!     (the zero-copy port of the literal implementation, piece 3c part 5).
//!
//! The JS order (rules.js:85-128, first match wins):
//!   1. rm-recursive-force
//!   2. git-push-force
//!   3. git-reset-hard
//!   4. dd
//!   5. mkfs
//!   6. chmod-chown-R-outside-home
//!   7. pipe-to-shell
//!   8. sudo
//!   9. sensitive-path
//!
//! We preserve this order by evaluating rules in JS order, using the
//! RegexSet results and pre-filters to skip work.

use std::sync::LazyLock;
use regex::{Regex, RegexSet};
use crate::fast::sensitive::command_touches_sensitive_path_fast;
use crate::fast::RuleId;

/// The pure-regex patterns in JS order (rules.js:85-128), except rm and
/// chmod (token-based, handled separately) and pipe-to-shell (needs an
/// interpolated JS whitespace class, so it is the separate
/// `RE_PIPE_TO_SHELL_FAST` regex below).
static RE_DANGEROUS_BASH: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new(&[
        // 0: git-push-cmd (pattern for "git push")
        r#"(^|[\s;|&])git\s+push(\s|$)"#,
        // 1: git-push-flag (--force, --force-with-lease, or -f)
        r#"(--force(-with-lease)?|-f)(\s|$)"#,
        // 2: git-reset-cmd (pattern for "git reset")
        r#"(^|[\s;|&])git\s+reset(\s|$)"#,
        // 3: git-reset-hard (--hard)
        r#"--hard(\s|$)"#,
        // 4: dd
        r#"(^|\s)dd(\s|$)"#,
        // 5: mkfs
        r"\bmkfs(\.[a-z0-9]+)?\b",
        // 6: sudo (JS pattern: /(^|\s)sudo(\s|$)/ — sudo as a standalone word)
        r#"(^|\s)sudo(\s|$)"#,
    ])
    .unwrap()
});

/// JavaScript's `\s` (byte-identical to rules.rs JS_WS) and `\S`.
const JS_WS_BASH: &str =
    r"[\t\n\v\f\r \u{A0}\u{FEFF}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}]";
const JS_NWS_BASH: &str =
    r"[^\t\n\v\f\r\u{A0}\u{FEFF}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}]";

/// rules.js:120 — pipe-to-shell, the exact JS pattern: curl/wget anywhere,
/// then any characters (including further pipes and newlines), then `|`,
/// optional `sudo`, an optional non-whitespace path prefix (`/bin/`), and
/// `sh` or `bash` as a trailing word. The simplified form missed `| /bin/sh`
/// and `| sudo sh`.
static RE_PIPE_TO_SHELL_FAST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(^|{ws})(curl|wget)\b[\s\S]*\|{ws}*(sudo{ws}+)?({nws}*/)?(ba)?sh({ws}|$)",
        ws = JS_WS_BASH,
        nws = JS_NWS_BASH
    ))
    .unwrap()
});

/// Check if a command matches any dangerous-bash pattern, returning the first
/// match in JS order. Returns `None` if the command is safe.
pub fn dangerous_bash_rule_fast(command: &str, home: &str) -> Option<RuleId> {
    // Pre-filters: skip RegexSet if the command cannot match any pattern.
    // All eight patterns require at least one of these substrings.
    if !command.contains("git") && !command.contains("dd") && !command.contains("mkfs")
        && !command.contains("curl") && !command.contains("wget") && !command.contains("sudo") {
        // Still check rm, chmod (token-based), and sensitive-path.
        if let Some(rule) = check_token_based_rules(command, home) {
            return Some(rule);
        }
        // sensitive-path: check even when RegexSet is skipped.
        if command_touches_sensitive_path_fast(command, home) {
            return Some(RuleId::DeferBashSensitivePath);
        }
        return None;
    }

    // Run the RegexSet once on the whole command.
    let matches = RE_DANGEROUS_BASH.matches(command);

    // JS order: rm, git-push, git-reset, dd, mkfs, chmod, pipe, sudo, sensitive.
    // rm and chmod are token-based; check them first if pre-filters pass.
    if let Some(rule) = check_token_based_rules(command, home) {
        return Some(rule);
    }

    // git-push-force: need both patterns (0 and 1) on the same segment.
    if matches.matched(0) && matches.matched(1) && command.contains("git") {
        if has_segment_with_both(command, 0, 1) {
            return Some(RuleId::DeferBashGitPushForce);
        }
    }

    // git-reset-hard: need both patterns (2 and 3) on the same segment.
    if matches.matched(2) && matches.matched(3) && command.contains("git") {
        if has_segment_with_both(command, 2, 3) {
            return Some(RuleId::DeferBashGitResetHard);
        }
    }

    // dd, mkfs, pipe-to-shell, sudo: single-pattern rules.
    if matches.matched(4) {
        return Some(RuleId::DeferBashDd);
    }
    if matches.matched(5) {
        return Some(RuleId::DeferBashMkfs);
    }
    if RE_PIPE_TO_SHELL_FAST.is_match(command) {
        return Some(RuleId::DeferBashPipeToShell);
    }
    if matches.matched(6) {
        return Some(RuleId::DeferBashSudo);
    }

    // sensitive-path: zero-copy helper (same decisions as the literal one).
    if command_touches_sensitive_path_fast(command, home) {
        return Some(RuleId::DeferBashSensitivePath);
    }

    None
}

/// Check rm-recursive-force and chmod-chown-R-outside-home (token-based rules).
fn check_token_based_rules(command: &str, home: &str) -> Option<RuleId> {
    // rm-recursive-force: gate with substring check.
    if command.contains("rm") && crate::rules::match_rm_recursive_force(command) {
        return Some(RuleId::DeferBashRmRecursiveForce);
    }

    // chmod-chown-R-outside-home: gate with substring check.
    if (command.contains("chmod") || command.contains("chown"))
        && crate::rules::match_recursive_chmod_chown_outside_home(command, home) {
        return Some(RuleId::DeferBashChmodChownROutsideHome);
    }

    None
}

/// Check if any segment of the command contains both patterns (for git rules).
fn has_segment_with_both(command: &str, pattern_a: usize, pattern_b: usize) -> bool {
    // Split into segments (|, ;, &, \n) and check each.
    for segment in command.split(['|', ';', '&', '\n']) {
        let seg_matches = RE_DANGEROUS_BASH.matches(segment);
        if seg_matches.matched(pattern_a) && seg_matches.matched(pattern_b) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_command_returns_none() {
        assert_eq!(dangerous_bash_rule_fast("ls -la", "/home/test"), None);
        assert_eq!(dangerous_bash_rule_fast("echo hello", "/home/test"), None);
    }

    #[test]
    fn detects_rm_recursive_force() {
        assert_eq!(
            dangerous_bash_rule_fast("rm -rf /tmp/test", "/home/test"),
            Some(RuleId::DeferBashRmRecursiveForce)
        );
    }

    #[test]
    fn detects_git_push_force() {
        assert_eq!(
            dangerous_bash_rule_fast("git push --force origin main", "/home/test"),
            Some(RuleId::DeferBashGitPushForce)
        );
    }

    #[test]
    fn detects_sudo() {
        assert_eq!(
            dangerous_bash_rule_fast("sudo apt install", "/home/test"),
            Some(RuleId::DeferBashSudo)
        );
    }
}
