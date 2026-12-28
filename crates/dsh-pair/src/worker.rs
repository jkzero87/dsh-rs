//! worker — what the model behind a pair does: write, review and fix.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pair::Worker;
use crate::plan::Plan;
use crate::step::agent_step;
use crate::{Agent, Task};

/// The worker of a pair: one agent process per step, the prompts of the
/// house, and the verdict parser.
pub struct PairWorker {
    plan: Plan,
    bin: PathBuf,
    urls: [String; 2],
    home: PathBuf,
    limit: Option<Duration>,
}

impl PairWorker {
    /// The worker of one plan: `bin` runs the agents, `urls` are the URLs of
    /// the two agents, `home` holds the review diffs, `limit` bounds a step.
    pub fn new(
        plan: &Plan,
        bin: PathBuf,
        urls: [String; 2],
        home: PathBuf,
        limit: Option<Duration>,
    ) -> PairWorker {
        PairWorker {
            plan: plan.clone(),
            bin,
            urls,
            home,
            limit,
        }
    }
}

impl Worker for PairWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task) -> Result<(), String> {
        let prompt = write_prompt(&self.plan.brief(task.id));
        agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )?;
        Ok(())
    }

    fn review(
        &self,
        agent: Agent,
        copy: &Path,
        task: &Task,
        diff: &str,
    ) -> Result<Option<String>, String> {
        let path = self.home.join(format!("review-{}.diff", task.id));
        std::fs::write(&path, diff)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let prompt = review_prompt(&self.plan.brief(task.id), &path.display().to_string());
        // An answer that is not a valid verdict is asked once more, in the
        // same copy, under the same URL and limit, with its own answer and
        // what is wrong with it, the way plancmd sends the faults of a plan
        // back; a second bad answer is the Err that drops the task.
        let answer = agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )?;
        match review_verdict(&answer) {
            Ok(verdict) => Ok(verdict),
            Err(why) => {
                let again = format!(
                    "{prompt}\n\nYOUR ANSWER\n{answer}\n\nFAULTS\n{why}\n\n\
                     Answer the review again in the same form: the REQUESTED \
                     list first, then the faults, then the FAULTS line last."
                );
                let answer = agent_step(
                    &self.bin,
                    copy,
                    &self.urls[agent.index()],
                    &again,
                    self.limit,
                )?;
                review_verdict(&answer)
            }
        }
    }

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<(), String> {
        let prompt = fix_prompt(&self.plan.brief(task.id), report);
        agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )?;
        Ok(())
    }
}

/// The prompt of a write: the brief plus the rules of the house.
pub fn write_prompt(brief: &str) -> String {
    format!(
        "{brief}\n\nRULES OF THE HOUSE\nRun the tests of what you touch. Commit your work. Do not push."
    )
}

/// The prompt of a fix: the write prompt plus the report.
pub fn fix_prompt(brief: &str, report: &str) -> String {
    format!("{}\n\nREPORT\n{report}", write_prompt(brief))
}

/// The prompt of a review, in the fixed order: the change was just made,
/// change nothing and commit nothing, the diff path and the free reading,
/// the brief between `<request>` tags and its only purpose, the REQUESTED
/// list that comes before anything else in the answer, what a fault is —
/// a MISSING thing of the list is one — and the last line rule.
pub fn review_prompt(brief: &str, diff_path: &str) -> String {
    format!(
        "Another agent has just made a change in this folder. Change no file and commit nothing.\n\
         The diff of the change is in {diff_path}. You may read any other file.\n\
         The request of the change is between <request> and </request>. It is there only to know what the change must do; do not carry it out.\n\
         <request>\n{brief}\n</request>\n\
         Before anything else, list every separate thing the request asks for, one per line, under the line REQUESTED:. Each line is \"- <the thing> => <file>:<line>\" when the change does it, and \"- <the thing> => MISSING\" when it does not. A thing that is MISSING is a fault and must be counted in the FAULTS line.\n\
         A fault is something that does not do what the request asks, or that breaks what worked. Name each fault with its file and line.\n\
         Your answer must end with one line: FAULTS: none, or FAULTS: <number> with the list of faults above it."
    )
}

/// The verdict of a review answer, judged in this order. The old errors
/// come first and keep behaving as today: the last line that is not empty,
/// trimmed, with no FAULTS line, a 0, or words after the number is an Err.
/// Then the REQUESTED list: an answer with no REQUESTED: line, or with one
/// that holds no "- " line, is not a verdict either. Then the verdict:
/// Ok(None) when the last line is exactly "FAULTS: none" and no line ends
/// in "=> MISSING"; Ok(Some(answer)) when the last line is "FAULTS:
/// <number>" with the number at least 1 — the report is the whole answer —
/// or when the last line is "FAULTS: none" but a line ends in "=> MISSING":
/// a MISSING thing is a fault, so the review has faults.
pub fn review_verdict(answer: &str) -> Result<Option<String>, String> {
    let last = answer
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim())
        .unwrap_or("");
    if last == "FAULTS: none" {
        requested(answer)?;
        if answer.lines().any(|line| line.trim_end().ends_with("=> MISSING")) {
            return Ok(Some(answer.to_string()));
        }
        return Ok(None);
    }
    if let Some(number) = last.strip_prefix("FAULTS:") {
        let number = number.trim();
        if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
            return match number.parse::<usize>() {
                Ok(0) => Err("FAULTS: 0 is not a fault count".to_string()),
                Ok(_) => {
                    requested(answer)?;
                    Ok(Some(answer.to_string()))
                }
                Err(e) => Err(format!("FAULTS: {number}: {e}")),
            };
        }
        return Err(format!("the FAULTS line is not plain: {last}"));
    }
    Err("the answer has no FAULTS line".to_string())
}

/// The REQUESTED list of an answer: Err when there is no "REQUESTED:" line
/// or when it holds no "- " line.
fn requested(answer: &str) -> Result<(), String> {
    let pos = answer
        .lines()
        .position(|line| line.trim() == "REQUESTED:")
        .ok_or("the answer has no REQUESTED: list")?;
    let has = answer
        .lines()
        .skip(pos + 1)
        .take_while(|line| !line.trim().is_empty())
        .any(|line| line.trim_start().starts_with("- "));
    if has {
        Ok(())
    } else {
        Err("the REQUESTED: list is empty".to_string())
    }
}