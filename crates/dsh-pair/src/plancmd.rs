//! plancmd — the `plan` subcommand: the JSON plan loop. An agent reads the
//! repo and answers with the plan in JSON; the program checks it with
//! [`Plan::parse`] and sends the faults back to the agent, at most 3 times;
//! it writes the plan that passed and prints its measure. The agent works in
//! the real repo: git status is compared before and after every call, and a
//! change is an Err that names the files, never undone. Every option is
//! optional with the default of [`crate::defaults`] — --repo the current
//! folder, --home $HOME/dsh-pair-home, --agent-bin the file dsh-rs beside
//! the program, --url the default URL, --out plan.json in the home — and
//! only the GOAL is required. planning.json in the home says the state of
//! the plan: planning at the start, ready when plan.json is written, failed
//! with the error text on any Err path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::plan::{Measure, Plan};
use crate::step::agent_step;

/// The prompt of the plan, with the goal put where {goal} is.
const PROMPT: &str = include_str!("plan_prompt.txt");

/// The limit of one call: 30 minutes.
const LIMIT: Duration = Duration::from_secs(30 * 60);

/// The usage of the subcommand.
const USAGE: &str =
    "usage: dsh-pair plan [--repo DIR] [--home DIR] [--agent-bin FILE] [--url URL] [--out FILE] \"GOAL\"";

/// The `plan` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let (repo, home, bin, url, out, goal) = parse(&args)?;
    let repo = Path::new(&repo);
    let bin = Path::new(&bin);
    let out = Path::new(&out);
    let home = Path::new(&home);
    // planning.json in the home: planning at the start, ready when the plan
    // is written, failed with the error text on any Err path. A failure to
    // write or update is one warning on stderr and the command goes on.
    let started_at_ms = now_ms();
    write_planning(home, &goal, "planning", None, started_at_ms);
    match plan_loop(repo, bin, &url, out, &goal) {
        Ok(()) => {
            write_planning(home, &goal, "ready", None, started_at_ms);
            Ok(())
        }
        Err(e) => {
            write_planning(home, &goal, "failed", Some(&e), started_at_ms);
            Err(e)
        }
    }
}

/// The JSON plan loop: the faults go back at most 3 times, then the plan
/// that passed is written to `out` and its measure printed. A plan that
/// parses Ok but leaves one agent waiting is a fault like the others: it
/// goes back with the same prompt append and is kept with its measure as a
/// candidate. When the tries run out and candidates exist, the kept
/// candidate with the best number is accepted with one warning line on
/// stderr instead of failing; with no candidate the loop fails as before.
fn plan_loop(repo: &Path, bin: &Path, url: &str, out: &Path, goal: &str) -> Result<(), String> {
    let mut prompt = PROMPT.replace("{goal}", goal);
    let mut sends = 0;
    // The plans that parse Ok with the waiting fault as their only fault,
    // kept with their measure, one for each try; written only when the
    // tries run out.
    let mut kept: Vec<(Plan, Measure)> = Vec::new();
    loop {
        let before = status(repo)?;
        let answer = agent_step(bin, repo, &url, &prompt, Some(LIMIT))?;
        let after = status(repo)?;
        if after != before {
            return Err(format!(
                "the agent changed the repo: {}",
                changed(&before, &after).join(", ")
            ));
        }
        // The fault of the answer: the faults of a plan that does not
        // parse, or the waiting fault of a plan that parses Ok. The
        // waiting check runs only on a plan that parses: a plan whose
        // parse returned Err is sent back with its own faults alone and
        // is never kept.
        let parsed = match json_part(&answer) {
            Ok(json) => Plan::parse(&json),
            Err(why) => Err(vec![why]),
        };
        let fault: String = match parsed {
            Ok(plan) => {
                let measure = plan.measure();
                // A plan with two or more tasks whose total minutes
                // divided by the longest chain of needs is under 1.6
                // leaves one agent waiting.
                if plan.tasks.len() < 2
                    || measure.longest <= 0.0
                    || measure.total / measure.longest >= 1.6
                {
                    write_plan(&plan, out)?;
                    print_measure(&plan);
                    return Ok(());
                }
                let fault = waiting_fault(&plan, &measure);
                kept.push((plan, measure));
                fault
            }
            Err(faults) => faults.join("\n"),
        };
        // The fault goes back to the planner in the same loop as the other
        // faults. When the tries run out, the kept candidate with the best
        // number is accepted with one warning line on stderr, and with no
        // candidate the loop fails with the last fault, as before.
        if sends >= 3 {
            return match best_kept(&kept) {
                Some(candidate) => accept_kept(candidate, out),
                None => Err(fault),
            };
        }
        sends += 1;
        prompt = append_fault(&prompt, &answer, &fault);
    }
}

/// The waiting fault: one string naming the tasks of the longest chain by
/// id and title, the minutes and the best number, and the repair guidance.
fn waiting_fault(plan: &Plan, measure: &Measure) -> String {
    let chain = measure
        .chain
        .iter()
        .map(|id| format!("task {id} ({})", plan.tasks[*id].title))
        .collect::<Vec<_>>()
        .join(" -> ");
    format!(
        "the plan leaves an agent waiting: the longest chain is {chain}, \
         {} of {} minutes, best {:.2}x, under 1.6x; repair it: first a \
         short task that leaves the signatures with empty bodies, then the \
         parts in files of their own that need only that short task, and no \
         chain made only because two tasks share a file",
        measure.longest, measure.total, measure.best
    )
}

/// The kept candidate with the best number: the highest `measure.best`,
/// and on a tie the first kept.
fn best_kept(kept: &[(Plan, Measure)]) -> Option<&(Plan, Measure)> {
    kept.iter()
        .reduce(|best, candidate| {
            if candidate.1.best > best.1.best {
                candidate
            } else {
                best
            }
        })
}

/// Accepts a kept candidate when the tries run out: the plan is written
/// exactly as the Ok path writes it, its measure printed, and one warning
/// line on stderr instead of failing.
fn accept_kept(candidate: &(Plan, Measure), out: &Path) -> Result<(), String> {
    let (plan, measure) = candidate;
    write_plan(plan, out)?;
    print_measure(plan);
    eprintln!(
        "dsh-pair: the plan leaves one agent waiting, accepted anyway at best {:.2}x",
        measure.best
    );
    Ok(())
}

/// Writes the plan to `out`: the pretty JSON with a final newline.
fn write_plan(plan: &Plan, out: &Path) -> Result<(), String> {
    let text =
        serde_json::to_string_pretty(plan).map_err(|e| format!("cannot write the plan: {e}"))?;
    std::fs::write(out, format!("{text}\n"))
        .map_err(|e| format!("cannot write {}: {e}", out.display()))
}

/// The prompt with the answer and the faults sent back, and the correction
/// ask: the same append the other faults use.
fn append_fault(prompt: &str, answer: &str, why: &str) -> String {
    format!(
        "{prompt}\n\nYOUR ANSWER\n{answer}\n\nFAULTS\n{why}\n\n\
         Correct the whole plan and answer with the whole plan in JSON again."
    )
}

/// The arguments: --repo DIR, --home DIR, --agent-bin FILE, --url URL and
/// --out FILE, all optional with the defaults of [`crate::defaults`], and
/// one positional GOAL, required. The one parser of [`crate::args`] reads
/// them: Err with the usage when the GOAL is missing or a flag's value is
/// missing, an Err naming the second positional when there are two, and an
/// Err naming an unknown option with the usage.
fn parse(args: &[String]) -> Result<(String, String, String, String, String, String), String> {
    let parsed = crate::args::parse(
        args,
        &["--repo", "--home", "--agent-bin", "--url", "--out"],
        USAGE,
    )?;
    let goal = parsed
        .positional
        .as_ref()
        .cloned()
        .ok_or_else(|| USAGE.to_string())?;
    let home = match crate::args::last_of(&parsed, "--home") {
        Some(home) => home,
        None => crate::defaults::default_home(std::env::var("HOME").ok())?.display().to_string(),
    };
    let repo = match crate::args::last_of(&parsed, "--repo") {
        Some(repo) => repo,
        None => crate::defaults::default_repo(&current_dir()?).display().to_string(),
    };
    let bin = match crate::args::last_of(&parsed, "--agent-bin") {
        Some(bin) => bin,
        None => crate::defaults::default_agent_bin(&current_exe()?).display().to_string(),
    };
    let url = crate::args::last_of(&parsed, "--url")
        .unwrap_or_else(|| crate::defaults::DEFAULT_URL.to_string());
    let out = match crate::args::last_of(&parsed, "--out") {
        Some(out) => out,
        None => crate::defaults::default_plan_out(Path::new(&home)).display().to_string(),
    };
    Ok((repo, home, bin, url, out, goal))
}

/// The current dir, a failure as an Err naming it.
fn current_dir() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("current_dir: {e}"))
}

/// The running program, a failure as an Err naming it.
fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("current_exe: {e}"))
}

/// The time in unix milliseconds, 0 when the clock is before the epoch.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// planning.json in the home: the home is made when missing, and the file
/// goes through a temporary file and a rename. A failure to write or update
/// is one warning on stderr and the command goes on.
fn write_planning(home: &Path, goal: &str, state: &str, error: Option<&str>, started_at_ms: u64) {
    let _ = std::fs::create_dir_all(home);
    let json = serde_json::json!({
        "state": state,
        "started_at_ms": started_at_ms,
        "pid": std::process::id(),
        "goal": goal,
        "error": error,
    });
    crate::runcmd::write_json_atomic(&home.join("planning.json"), &json, "planning.json");
}

/// The JSON of the answer: from the first `{` to the last `}`. Err when the
/// answer has no braces, or a closing brace before the opening one.
fn json_part(answer: &str) -> Result<String, String> {
    match (answer.find('{'), answer.rfind('}')) {
        (Some(start), Some(end)) if end >= start => Ok(answer[start..=end].to_string()),
        _ => Err("the answer has no JSON".to_string()),
    }
}

/// The git status --porcelain lines of `repo`, empty when clean.
fn status(repo: &Path) -> Result<Vec<String>, String> {
    let out = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo)
        .output()
        .map_err(|e| format!("cannot run git in {}: {e}", repo.display()))?;
    if !out.status.success() {
        return Err(format!(
            "git status in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.to_string())
        .collect())
}

/// The lines of `after` that are not in `before`: the paths the agent
/// changed, taken from the status lines.
fn changed(before: &[String], after: &[String]) -> Vec<String> {
    after
        .iter()
        .filter(|line| !before.contains(line))
        .map(|line| line[3..].to_string())
        .collect()
}

/// The measure of the plan, one per line.
fn print_measure(plan: &Plan) {
    let measure = plan.measure();
    println!("total {}", measure.total);
    println!(
        "longest {}, chain {:?}",
        measure.longest, measure.chain
    );
    println!("best {:.2}x", measure.best);
    if measure.hubs.is_empty() {
        println!("hubs: none");
    } else {
        let hubs = measure
            .hubs
            .iter()
            .map(|(file, count)| format!("{file} x{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("hubs: {hubs}");
    }
}