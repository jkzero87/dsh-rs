//! Title-bar status (Juan 2026-12-23): the git state of the active
//! session's folder and the state of the graphics cards. Plain
//! [`std::process::Command`] — no shell, no new crates. The refresh loop
//! lives in `ChatView::start_title_status` (main.rs).

use std::process::Command;

/// One graphics card: memory used and total in MiB and the GPU temperature
/// in degrees Celsius, as `nvidia-smi` reports them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GpuCard {
    pub used_mb: u32,
    pub total_mb: u32,
    pub temp_c: u32,
}

/// What the title bar reads for one refresh: the git text of the folder on
/// screen (`None` when it is not a repo or the command fails) and the
/// graphics cards (empty when `nvidia-smi` fails).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TitleStatus {
    pub git: Option<String>,
    pub gpus: Vec<GpuCard>,
}

const TIMEOUT: &str = "timeout";
const TIMEOUT_SECS: &str = "2";

/// The git state of `folder` as title text, or `None` when the folder is
/// not a repo or the command fails:
///
/// - `"<branch> · N changed"` when there are changed or untracked files,
/// - else `"<branch> · N to push"` when the branch is ahead,
/// - else `"<branch> · up to date"` when a `# branch.ab` line exists,
/// - else `"<branch>"`.
pub fn git_status(folder: &str) -> Option<String> {
    let out = Command::new(TIMEOUT)
        .arg(TIMEOUT_SECS)
        .arg("git")
        .arg("-C")
        .arg(folder)
        .arg("status")
        .arg("--porcelain=v2")
        .arg("--branch")
        // The read must not lock the index: a concurrent `git` in the
        // folder stays fast.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let mut branch: Option<String> = None;
    let mut ahead: Option<i64> = None;
    let mut changed = 0u32;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            branch = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            ahead = rest.split_whitespace().next().and_then(|n| n.parse().ok());
        } else if line.starts_with("1 ")
            || line.starts_with("2 ")
            || line.starts_with("? ")
            || line.starts_with("u ")
        {
            // Porcelain v2: `1 ` modified, `2 ` name-status change, `? `
            // untracked, `u ` unmerged. `! ` (ignored) never counts.
            changed += 1;
        }
    }
    let branch = branch?;
    if changed > 0 {
        return Some(format!("{branch} · {changed} changed"));
    }
    match ahead {
        Some(ahead) if ahead > 0 => Some(format!("{branch} · {ahead} to push")),
        Some(_) => Some(format!("{branch} · up to date")),
        None => Some(branch),
    }
}

/// The graphics cards, one entry per `nvidia-smi` line (two cards give two
/// entries); an empty list on any error — no `timeout`, no `nvidia-smi`, a
/// failed exit or an unparseable line.
pub fn gpu_cards() -> Vec<GpuCard> {
    let out = match Command::new(TIMEOUT)
        .arg(TIMEOUT_SECS)
        .arg("nvidia-smi")
        .args([
            "--query-gpu=memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        Ok(out) => out,
        Err(_) => return Vec::new(),
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = match String::from_utf8(out.stdout) {
        Ok(text) => text,
        Err(_) => return Vec::new(),
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            let used_mb = fields.next()?.trim().parse().ok()?;
            let total_mb = fields.next()?.trim().parse().ok()?;
            let temp_c = fields.next()?.trim().parse().ok()?;
            Some(GpuCard {
                used_mb,
                total_mb,
                temp_c,
            })
        })
        .collect()
}