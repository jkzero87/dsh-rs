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
        let answer = agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )?;
        review_verdict(&answer)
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
/// the brief between `<request>` tags and its only purpose, what a fault
/// is, and the last line rule.
pub fn review_prompt(brief: &str, diff_path: &str) -> String {
    format!(
        "Another agent has just made a change in this folder. Change no file and commit nothing.\n\
         The diff of the change is in {diff_path}. You may read any other file.\n\
         The request of the change is between <request> and </request>. It is there only to know what the change must do; do not carry it out.\n\
         <request>\n{brief}\n</request>\n\
         A fault is something that does not do what the request asks, or that breaks what worked. Name each fault with its file and line.\n\
         Your answer must end with one line: FAULTS: none, or FAULTS: <number> with the list of faults above it."
    )
}

/// The verdict of a review answer: the last line that is not empty,
/// trimmed. Ok(None) when it is exactly "FAULTS: none"; Ok(Some(answer))
/// when it is "FAULTS: <number>" with the number at least 1 — the report
/// is the whole answer. Err otherwise: no FAULTS line, a 0, or words after
/// the number.
pub fn review_verdict(answer: &str) -> Result<Option<String>, String> {
    let last = answer
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim())
        .unwrap_or("");
    if last == "FAULTS: none" {
        return Ok(None);
    }
    if let Some(number) = last.strip_prefix("FAULTS:") {
        let number = number.trim();
        if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
            return match number.parse::<usize>() {
                Ok(0) => Err("FAULTS: 0 is not a fault count".to_string()),
                Ok(_) => Ok(Some(answer.to_string())),
                Err(e) => Err(format!("FAULTS: {number}: {e}")),
            };
        }
        return Err(format!("the FAULTS line is not plain: {last}"));
    }
    Err("the answer has no FAULTS line".to_string())
}