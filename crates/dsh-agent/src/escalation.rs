//! The sandbox escalation vocabulary (piece 8 step 12), copied from dsh's
//! `packages/sandbox/sandbox/src/escalation.ts`: the closed target
//! vocabulary, the argument-pairing validation, the audit reason format, and
//! the no-op rule for a target that is the effective mode or weaker.
//!
//! dsh-rs's effective mode is `workspace-write` everywhere: `bash` runs the
//! command in the bwrap profile with the working directory as the only
//! writable root, and `edit`/`write` refuse targets outside it. The only
//! escalation target wider than that is `danger-full-access`
//! (`WIDER_MODES["workspace-write"]`).

use serde_json::Value;

/// dsh-rs's effective sandbox mode: every call runs confined to the working
/// directory unless an escalation says otherwise.
pub const EFFECTIVE_MODE: &str = "workspace-write";

/// The closed escalation-target vocabulary (`ESCALATION_TARGETS`,
/// escalation.ts): every mode a call could ever escalate to. `read-only` is
/// the floor; nothing escalates to it.
pub const ESCALATION_TARGETS: [&str; 2] = ["workspace-write", "danger-full-access"];

/// What a `sandbox_permissions` request resolves to, after dsh's validation.
pub enum EscalationPlan {
    /// The requested mode is the effective one (or weaker): dsh's
    /// `approveEscalation` returns the effective mode without asking — the
    /// call runs normally, with no judge ask and no approval events.
    NoOp,
    /// Strictly wider than the effective mode: the guard judge decides
    /// first, and the approver is asked only when the judge defers.
    Widen {
        /// The requested mode.
        mode: String,
        /// The model's one-sentence reason, verbatim.
        justification: String,
    },
}

/// The audit reason `approval/asked` carries (escalation.ts, `approveEscalation`):
/// `escalate sandbox to <mode>: <justification>`. The guard judge parses the
/// mode back out of it (`dsh_guard::escalation_mode`), exactly as dsh's
/// approval listener parses the reason it stores.
pub fn escalation_reason(mode: &str, justification: &str) -> String {
    format!("escalate sandbox to {mode}: {justification}")
}

/// Validate and resolve one call's escalation request, in dsh's order:
/// `validateEscalationArgs` (the pairing rules and the non-empty
/// justification), then the mode against the closed target vocabulary (the
/// tool schema's enum), then against the effective mode (`approveEscalation`'
/// no-op branch and `WIDER_MODES`).
///
/// `Ok(None)`: the call carries no escalation request (neither argument).
/// `Err(text)`: the exact model-facing text, dsh's
/// `SandboxEscalationError` messages; nothing runs.
pub fn resolve(args: &Value) -> Result<Option<EscalationPlan>, String> {
    let sandbox_permissions = match args.get("sandbox_permissions") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("invalid arguments: sandbox_permissions must be a string")?,
        ),
    };
    let justification = match args.get("justification") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or("invalid arguments: justification must be a string")?,
        ),
    };

    // validateEscalationArgs (escalation.ts): the two arguments travel
    // together, and the justification is a non-empty sentence.
    if sandbox_permissions.is_some() && justification.is_none() {
        return Err("invalid escalation: sandbox_permissions requires a justification".to_string());
    }
    if justification.is_some() && sandbox_permissions.is_none() {
        return Err(
            "invalid escalation: justification is only valid together with sandbox_permissions"
                .to_string(),
        );
    }
    let Some(justification) = justification else {
        // No escalation request at all.
        return Ok(None);
    };
    if justification.trim().is_empty() {
        return Err("invalid justification: expected a non-empty sentence".to_string());
    }
    let mode = sandbox_permissions.expect("validated with the justification above");

    // The schema enum (ESCALATION_TARGETS), in dsh's json-schema wording:
    // `"sandbox_permissions" must be one of [...]`.
    if !ESCALATION_TARGETS.contains(&mode) {
        let allowed: Vec<String> = ESCALATION_TARGETS
            .iter()
            .map(|target| format!("\"{target}\""))
            .collect();
        return Err(format!(
            "\"sandbox_permissions\" must be one of [{}]",
            allowed.join(",")
        ));
    }

    // approveEscalation's no-op branch: a target that is the effective mode
    // (or weaker) needs no approval. dsh-rs has only workspace-write as the
    // effective mode, so this is the `mode == EFFECTIVE_MODE` case.
    if mode == EFFECTIVE_MODE {
        return Ok(Some(EscalationPlan::NoOp));
    }
    // WIDER_MODES[EFFECTIVE_MODE] is exactly ["danger-full-access"], and the
    // enum check above already pinned the mode to the closed vocabulary.
    Ok(Some(EscalationPlan::Widen {
        mode: mode.to_string(),
        justification: justification.to_string(),
    }))
}