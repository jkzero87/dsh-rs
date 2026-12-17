//! The Rust-shaped fast judge (piece 3c): same decisions as [`crate::judge`],
//! built for the shape of the real call — one raw arguments string in, one
//! borrowed verdict out.
//!
//! Design (see RESULTS.md "3c part 1"):
//!   - [`args`] scans the raw arguments JSON once and borrows the three
//!     string fields the judge reads (`command`, `file_path`, `input`)
//!     instead of building a `serde_json::Value` tree.
//!   - [`bash`] judges dangerous bash commands with one `RegexSet` pass plus
//!     substring pre-filters and allocation-free segment/token scans.
//!   - [`paths`] runs the sensitive/inside/outside-home checks on `Cow`
//!     paths, normalizing only when the target is not already normal.
//!   - [`judge`] wires the pieces in the exact decision order of
//!     `decideRequest` (lib/index.js) and returns a [`RuleId`], a `u16`
//!     discriminant with a static `as_str` — no `String` is built for the
//!     rule on the hot path.
//!
//! The literal judge (`crate::judge` + `crate::rules`) stays the reference:
//! difftest runs both judges plus the JS oracle over the four corpora and
//! requires zero mismatches before this module ships.

pub mod args;
pub mod bash;
pub mod judge;
pub mod judge_escalation;
pub mod sensitive;
pub mod paths;
pub mod shell;

pub use judge::judge_fast;

/// Every rule id the JS judge can log (index.js + rules.js), as a
/// discriminant so the hot path never formats a string. `as_str` returns the
/// exact string the JS judge logs; the `allow.*` tool rules are enumerated
/// because the allowed-once tool set is fixed (rules.js:35).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum RuleId {
    // allow.* (index.js:104-107, 114)
    AllowBashEscalationInsideHome = 0,
    AllowEscalationInsideHome,
    AllowWrite,
    AllowEdit,
    AllowApplyPatch,
    AllowRead,
    AllowGrep,
    AllowGlob,
    AllowWebFetch,
    AllowWebSearch,
    AllowBash,
    // defer.* — tool level (index.js:70, 87, 94, 96, 100, 108, 111, 118, 122, 125)
    DeferAlwaysUserTool,
    DeferArgumentsUnresolvable,
    DeferSensitivePath,
    DeferEscalationMode,
    DeferEscalationTargetUnknown,
    DeferEscalationOutsideHome,
    DeferUnknownTool,
    // defer.bash.* — command level (index.js:76, 81; rules.js:85-128)
    DeferBashUnparseable,
    DeferBashRmRecursiveForce,
    DeferBashGitPushForce,
    DeferBashGitResetHard,
    DeferBashDd,
    DeferBashMkfs,
    DeferBashChmodChownROutsideHome,
    DeferBashPipeToShell,
    DeferBashSudo,
    DeferBashSensitivePath,
}

impl RuleId {
    /// The exact rule string the JS judge logs for this id.
    pub fn as_str(self) -> &'static str {
        match self {
            RuleId::AllowBashEscalationInsideHome => "allow.bash-escalation-inside-home",
            RuleId::AllowEscalationInsideHome => "allow.escalation-inside-home",
            RuleId::AllowWrite => "allow.write",
            RuleId::AllowEdit => "allow.edit",
            RuleId::AllowApplyPatch => "allow.apply_patch",
            RuleId::AllowRead => "allow.read",
            RuleId::AllowGrep => "allow.grep",
            RuleId::AllowGlob => "allow.glob",
            RuleId::AllowWebFetch => "allow.web_fetch",
            RuleId::AllowWebSearch => "allow.web_search",
            RuleId::AllowBash => "allow.bash",
            RuleId::DeferAlwaysUserTool => "defer.always-user-tool",
            RuleId::DeferArgumentsUnresolvable => "defer.arguments-unresolvable",
            RuleId::DeferSensitivePath => "defer.sensitive-path",
            RuleId::DeferEscalationMode => "defer.escalation-mode",
            RuleId::DeferEscalationTargetUnknown => "defer.escalation-target-unknown",
            RuleId::DeferEscalationOutsideHome => "defer.escalation-outside-home",
            RuleId::DeferUnknownTool => "defer.unknown-tool",
            RuleId::DeferBashUnparseable => "defer.bash-unparseable",
            RuleId::DeferBashRmRecursiveForce => "defer.bash.rm-recursive-force",
            RuleId::DeferBashGitPushForce => "defer.bash.git-push-force",
            RuleId::DeferBashGitResetHard => "defer.bash.git-reset-hard",
            RuleId::DeferBashDd => "defer.bash.dd",
            RuleId::DeferBashMkfs => "defer.bash.mkfs",
            RuleId::DeferBashChmodChownROutsideHome => "defer.bash.chmod-chown-R-outside-home",
            RuleId::DeferBashPipeToShell => "defer.bash.pipe-to-shell",
            RuleId::DeferBashSudo => "defer.bash.sudo",
            RuleId::DeferBashSensitivePath => "defer.bash.sensitive-path",
        }
    }

    /// True for the ids that claim the ask (`allowed-once`).
    pub fn is_allow(self) -> bool {
        (self as u16) < RuleId::DeferAlwaysUserTool as u16
    }

    /// The id with this u16 discriminant, or None when out of range. The wasm
    /// `rule_names` export (piece 3d) hands the raw u16s to the JS loader; this
    /// is the host-side mirror of that mapping, and the test below keeps the
    /// two in sync.
    pub fn from_u16(value: u16) -> Option<RuleId> {
        Some(match value {
            0 => RuleId::AllowBashEscalationInsideHome,
            1 => RuleId::AllowEscalationInsideHome,
            2 => RuleId::AllowWrite,
            3 => RuleId::AllowEdit,
            4 => RuleId::AllowApplyPatch,
            5 => RuleId::AllowRead,
            6 => RuleId::AllowGrep,
            7 => RuleId::AllowGlob,
            8 => RuleId::AllowWebFetch,
            9 => RuleId::AllowWebSearch,
            10 => RuleId::AllowBash,
            11 => RuleId::DeferAlwaysUserTool,
            12 => RuleId::DeferArgumentsUnresolvable,
            13 => RuleId::DeferSensitivePath,
            14 => RuleId::DeferEscalationMode,
            15 => RuleId::DeferEscalationTargetUnknown,
            16 => RuleId::DeferEscalationOutsideHome,
            17 => RuleId::DeferUnknownTool,
            18 => RuleId::DeferBashUnparseable,
            19 => RuleId::DeferBashRmRecursiveForce,
            20 => RuleId::DeferBashGitPushForce,
            21 => RuleId::DeferBashGitResetHard,
            22 => RuleId::DeferBashDd,
            23 => RuleId::DeferBashMkfs,
            24 => RuleId::DeferBashChmodChownROutsideHome,
            25 => RuleId::DeferBashPipeToShell,
            26 => RuleId::DeferBashSudo,
            27 => RuleId::DeferBashSensitivePath,
            _ => return None,
        })
    }
}

/// Every rule name in `RuleId` discriminant order (0..=27) — the table the
/// wasm `rule_names` export (piece 3d) NUL-joins and hands to the JS loader
/// once at load, so JS can map the u16 of a verdict back to the rule string.
/// The test below checks every entry against [`RuleId::as_str`], so the table
/// cannot drift from the enum.
pub const RULE_NAMES: [&str; 28] = [
    "allow.bash-escalation-inside-home",
    "allow.escalation-inside-home",
    "allow.write",
    "allow.edit",
    "allow.apply_patch",
    "allow.read",
    "allow.grep",
    "allow.glob",
    "allow.web_fetch",
    "allow.web_search",
    "allow.bash",
    "defer.always-user-tool",
    "defer.arguments-unresolvable",
    "defer.sensitive-path",
    "defer.escalation-mode",
    "defer.escalation-target-unknown",
    "defer.escalation-outside-home",
    "defer.unknown-tool",
    "defer.bash-unparseable",
    "defer.bash.rm-recursive-force",
    "defer.bash.git-push-force",
    "defer.bash.git-reset-hard",
    "defer.bash.dd",
    "defer.bash.mkfs",
    "defer.bash.chmod-chown-R-outside-home",
    "defer.bash.pipe-to-shell",
    "defer.bash.sudo",
    "defer.bash.sensitive-path",
];

#[cfg(test)]
mod rule_names_tests {
    use super::{RuleId, RULE_NAMES};

    #[test]
    fn rule_names_match_the_enum_in_order() {
        assert_eq!(RULE_NAMES.len(), 28);
        for (id, name) in RULE_NAMES.iter().enumerate() {
            let id = u16::try_from(id).expect("28 ids fit in a u16");
            let rule = RuleId::from_u16(id).expect("every index 0..28 is a valid RuleId");
            assert_eq!(rule.as_str(), *name, "RULE_NAMES[{id}] drifted from RuleId");
            assert_eq!(rule as u16, id, "RULE_NAMES index is not the discriminant");
        }
        assert!(RuleId::from_u16(28).is_none());
        assert!(RuleId::from_u16(u16::MAX).is_none());
    }
}

/// The fast judge's answer: one rule id. `decision()` maps it to the JS
/// outcome string (`allowed-once` / `no-decision`), `rule()` to the logged
/// rule id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FastVerdict {
    pub rule: RuleId,
}

impl FastVerdict {
    pub fn new(rule: RuleId) -> FastVerdict {
        FastVerdict { rule }
    }
    /// The JS listener outcome this verdict maps to (index.js:255-256).
    pub fn decision(self) -> &'static str {
        if self.rule.is_allow() {
            "allowed-once"
        } else {
            "no-decision"
        }
    }
    /// The logged rule id — the exact string the JS judge logs.
    pub fn rule_str(self) -> &'static str {
        self.rule.as_str()
    }
}
