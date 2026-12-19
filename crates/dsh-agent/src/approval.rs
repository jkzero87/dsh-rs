//! The sandbox escalation answerers (piece 8 step 12).
//!
//! dsh routes a deferred escalation ask through the approval chain: a
//! terminal answerer when the session has one, and nothing at all when it
//! does not — without an available answerer the ask fails closed. This module
//! is that chain for dsh-rs's headless loop:
//!
//! - [`TerminalApprover`] shows the ask on stderr (tool, the exact command or
//!   path, the requested mode, the justification, the judge's rule) and reads
//!   one line from stdin; only `y` or `yes` approves.
//! - [`DenyAllApprover`] approves nothing: it stands in for the no-terminal
//!   case, where the ask must fail closed.
//!
//! The trait is deliberately one method (`ask` -> `bool`) so the tests can
//! script answers; the record of who decided rides the
//! [`crate::agent_loop::ApprovalRecord`] the tool builds around the answer.

use serde_json::Value;
use std::io::{IsTerminal, Write};

/// One escalation ask, put to the answerer exactly as the user should see
/// it: the tool being called, the exact command (bash) or resolved path
/// (edit/write), the requested mode, the model's justification, and the rule
/// the guard judge deferred with.
pub struct EscalationAsk<'a> {
    /// The tool name, e.g. `"bash"`, `"write"`.
    pub tool_name: &'a str,
    /// The exact command text or display path the ask is about.
    pub target: &'a str,
    /// The requested mode, always `"danger-full-access"` in dsh-rs today.
    pub mode: &'a str,
    /// The model's one-sentence reason, verbatim.
    pub justification: &'a str,
    /// The guard judge's defer rule, e.g. `"defer.escalation-outside-home"`.
    pub rule: &'a str,
    /// The id of the tool call the ask belongs to (piece 8 step 13): dsh's
    /// `approval/request` carries it as `callId`, so an answerer over the
    /// wire can tie the answer back to the exact call.
    pub call_id: &'a str,
    /// The call's parsed arguments (piece 10 step 3): the client's approval
    /// card shows what will be done — `edit`'s old and new text, `write`'s
    /// content — from these, without reading any file.
    pub arguments: &'a Value,
}

/// The answerer of one escalation ask: `true` approves, anything else denies.
/// A denied or unanswered ask fails closed: the call never runs.
pub trait Approver {
    fn ask(&mut self, ask: &EscalationAsk) -> bool;
}

/// Approves nothing. dsh-rs uses it when no terminal is available: the ask
/// then fails closed with the `unavailable` outcome (dsh's fail-closed rule:
/// a missing or unanswerable channel is never a grant).
pub struct DenyAllApprover;

impl Approver for DenyAllApprover {
    fn ask(&mut self, _ask: &EscalationAsk) -> bool {
        false
    }
}

/// Asks at the terminal: the ask goes to stderr, one line is read from
/// stdin, and only `y` or `yes` (trimmed) approves. An EOF or a read error
/// denies: without an answer the ask fails closed.
pub struct TerminalApprover;

impl Approver for TerminalApprover {
    fn ask(&mut self, ask: &EscalationAsk) -> bool {
        let label = if ask.tool_name == "bash" {
            "command"
        } else {
            "path"
        };
        let mut stderr = std::io::stderr();
        // Control characters in the command or justification are escaped: a
        // model-written string must not be able to drive the terminal.
        let _ = writeln!(stderr, "[sandbox] {} escalation request", ask.tool_name);
        let _ = writeln!(stderr, "tool: {}", ask.tool_name);
        let _ = writeln!(stderr, "{label}: {}", escape_control(ask.target));
        let _ = writeln!(stderr, "mode: {}", ask.mode);
        let _ = writeln!(
            stderr,
            "justification: {}",
            escape_control(ask.justification)
        );
        let _ = writeln!(stderr, "judge rule: {}", ask.rule);
        let _ = write!(stderr, "approve? [y/N] ");
        let _ = stderr.flush();
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            // EOF (stdin closed, e.g. /dev/null) denies.
            Ok(0) => false,
            Ok(_) => {
                let answer = line.trim();
                answer == "y" || answer == "yes"
            }
            Err(_) => false,
        }
    }
}

/// True when this process can ask at a terminal: both stdin and stderr are
/// terminals. The live binary picks its approver with this; a run without a
/// terminal gets the deny-all approver and fails closed.
pub fn terminal_available() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Escape the C0 control characters and DEL as `\xNN`, so a command or a
/// justification carrying control characters cannot repaint the terminal
/// prompt. Every other character, multibyte ones included, passes through.
pub fn escape_control(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c < '\u{20}' || c == '\u{7f}' {
            out.push_str("\\x");
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let code = u32::from(c);
            out.push(HEX[((code >> 4) & 0x0f) as usize] as char);
            out.push(HEX[(code & 0x0f) as usize] as char);
        } else {
            out.push(c);
        }
    }
    out
}
