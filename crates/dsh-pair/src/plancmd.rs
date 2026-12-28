//! plancmd — the `plan` subcommand: the JSON plan loop. An agent reads the
//! repo and answers with the plan in JSON; the program checks it with
//! [`Plan::parse`] and sends the faults back to the agent, at most 3 times;
//! it writes the plan that passed and prints its measure. The agent works in
//! the real repo: git status is compared before and after every call, and a
//! change is an Err that names the files, never undone.

use std::path::Path;
use std::time::Duration;

use crate::plan::Plan;
use crate::step::agent_step;

/// The prompt of the plan, with the goal put where {goal} is.
const PROMPT: &str = include_str!("plan_prompt.txt");

/// The limit of one call: 30 minutes.
const LIMIT: Duration = Duration::from_secs(30 * 60);

/// The usage of the subcommand.
const USAGE: &str =
    "usage: dsh-pair plan --repo DIR --agent-bin FILE --url URL --out FILE \"GOAL\"";

/// The `plan` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let (repo, bin, url, out, goal) = parse(&args)?;
    let repo = Path::new(&repo);
    let bin = Path::new(&bin);
    let out = Path::new(&out);
    let mut prompt = PROMPT.replace("{goal}", &goal);
    let mut sends = 0;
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
        match json_part(&answer)
            .and_then(|json| Plan::parse(&json).map_err(|faults| faults.join("\n")))
        {
            Ok(plan) => {
                let text = serde_json::to_string_pretty(&plan)
                    .map_err(|e| format!("cannot write the plan: {e}"))?;
                std::fs::write(out, format!("{text}\n"))
                    .map_err(|e| format!("cannot write {}: {e}", out.display()))?;
                print_measure(&plan);
                return Ok(());
            }
            Err(why) => {
                if sends >= 3 {
                    return Err(why);
                }
                sends += 1;
                prompt = format!(
                    "{prompt}\n\nYOUR ANSWER\n{answer}\n\nFAULTS\n{why}\n\n\
                     Correct the whole plan and answer with the whole plan in JSON again."
                );
            }
        }
    }
}

/// The five arguments: --repo DIR, --agent-bin FILE, --url URL, --out FILE
/// and one positional GOAL, the last argument. Err with the usage when a
/// flag is missing, its value is missing, or there is no goal.
fn parse(args: &[String]) -> Result<(String, String, String, String, String), String> {
    let usage = || USAGE.to_string();
    let mut repo = None;
    let mut bin = None;
    let mut url = None;
    let mut out = None;
    let mut i = 0;
    while i < args.len() {
        let value = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| USAGE.to_string())
        };
        match args[i].as_str() {
            "--repo" => repo = Some(value(&mut i)?),
            "--agent-bin" => bin = Some(value(&mut i)?),
            "--url" => url = Some(value(&mut i)?),
            "--out" => out = Some(value(&mut i)?),
            _ => i += 1,
        }
    }
    let goal = args.last().cloned().ok_or_else(|| USAGE.to_string())?;
    Ok((
        repo.ok_or_else(usage)?,
        bin.ok_or_else(usage)?,
        url.ok_or_else(usage)?,
        out.ok_or_else(usage)?,
        goal,
    ))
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