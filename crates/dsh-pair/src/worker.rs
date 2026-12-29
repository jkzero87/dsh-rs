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
        let mut prompt = fix_prompt(&self.plan.brief(task.id), report);
        // The fix of a proving task may change the tests or the files of
        // what it proves: the request and the gives of that task decide
        // which of the two is wrong, and a test is never weakened to make
        // it pass.
        if let Some(n) = self.plan.tasks[task.id].proves {
            prompt.push_str(&format!(
                "\n\nTHIS TASK PROVES TASK {n}\nThis task proves task {n}, whose code is written from the same signatures. The fix may change the tests or the files of task {n}. Decide by the request and the gives of task {n} which of the two is wrong. Never weaken a test to make it pass."
            ));
        }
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
         Before anything else, list every separate thing the request asks for, one per line, under the line REQUESTED:. Each line is \"- <the thing> => <file>:<line>\" when the change does it, and \"- <the thing> => MISSING\" when it does not. An example written in the request is a thing requested too, wherever it is in the text. A thing that is MISSING is a fault and must be counted in the FAULTS line.\n\
         A fault is something that does not do what the request asks, or that breaks what worked. Name each fault with its file and line.\n\
         Your answer must end with one line: FAULTS: none, or FAULTS: <number> with the list of faults above it."
    )
}

/// The verdict of a review answer, judged by its content, not its form.
/// The old errors come first and keep behaving as today: the last line that
/// is not empty, trimmed, with no FAULTS line, a 0, or words after the
/// number is an Err. Every comparison takes a copy of the line with all *
/// and ` characters off, then trimmed (unwrap_mark): the REQUESTED: heading
/// also with # before it or marks anywhere, the FAULTS line and the "=>
/// MISSING" tail with marks anywhere or a full stop after the word, inside
/// or outside the marks.
/// Then the verdict: Ok(None) when the last line is "FAULTS: none" and no
/// line ends in "=> MISSING"; Ok(Some(answer)) when the last line is "FAULTS:
/// <number>" with the number at least 1 — the report is the whole answer —
/// or when the last line is "FAULTS: none" but a line ends in "=> MISSING":
/// a MISSING thing is a fault, so the review has faults.
pub fn review_verdict(answer: &str) -> Result<Option<String>, String> {
    let last = answer
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(|line| unwrap_mark(line.trim()))
        .unwrap_or_default();
    if last == "FAULTS: none" {
        requested(answer)?;
        if answer.lines().any(|line| ends_in_missing(line)) {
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

/// One rule for every comparison: a copy of the line with every * and `
/// character taken off, then trimmed. A form of the same line, not of its
/// content, so `**REQUESTED:**` and `REQUESTED:` compare equal.
fn unwrap_mark(line: &str) -> String {
    line.chars()
        .filter(|c| *c != '*' && *c != '`')
        .collect::<String>()
        .trim()
        .to_string()
}

/// True when the line is the REQUESTED: heading, in any of its forms: the
/// plain line, with # before it, or with * or ` marks anywhere (all taken
/// off before the compare).
fn is_requested_heading(line: &str) -> bool {
    let line = line.trim();
    let line = line.trim_start_matches('#').trim_start();
    unwrap_mark(line) == "REQUESTED:"
}

/// True when the line is the FAULTS line that ends the list: its trimmed
/// content, unwrapped, starts with "FAULTS:".
fn is_faults_line(line: &str) -> bool {
    unwrap_mark(line.trim()).starts_with("FAULTS:")
}

/// True when the line is a thing requested: a bullet of "- " or "* " that
/// holds "=>". A bullet without "=>" is a fault, not a thing requested.
fn is_requested_item(line: &str) -> bool {
    let line = line.trim_start();
    (line.starts_with("- ") || line.starts_with("* ")) && line.contains("=>")
}

/// True when the line ends in "=> MISSING", in any of its forms: the tail
/// also with * or ` marks anywhere (all taken off), or a full stop after
/// the word, inside or outside the marks.
fn ends_in_missing(line: &str) -> bool {
    match line.trim_end().rfind("=>") {
        Some(i) => {
            let word = unwrap_mark(line[i + 2..].trim());
            let word = word.strip_suffix('.').unwrap_or(&word);
            word == "MISSING"
        }
        None => false,
    }
}

/// The REQUESTED list of an answer: Err when there is no REQUESTED:
/// heading or when it holds no item. The list is every line after the
/// heading and before the FAULTS line that is a bullet with "=>"; empty
/// lines do not end it.
fn requested(answer: &str) -> Result<(), String> {
    let lines: Vec<&str> = answer.lines().collect();
    let pos = lines
        .iter()
        .position(|line| is_requested_heading(line))
        .ok_or("the answer has no REQUESTED: list")?;
    let has = lines[pos + 1..]
        .iter()
        .take_while(|line| !is_faults_line(line))
        .any(|line| is_requested_item(line));
    if has {
        Ok(())
    } else {
        Err("the REQUESTED: list is empty".to_string())
    }
}