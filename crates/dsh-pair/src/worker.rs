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
    /// The original repo: every prompt of a copy step goes through
    /// [`prompt_in_copy`] with it before it reaches the agent.
    repo: PathBuf,
    /// $HOME, for the `~/...` and `$HOME/...` forms of the repo path.
    user_home: String,
}

impl PairWorker {
    /// The worker of one plan: `bin` runs the agents, `urls` are the URLs of
    /// the two agents, `home` holds the review diffs, `limit` bounds a step,
    /// `repo` is the original repo the prompts are rewritten for.
    pub fn new(
        plan: &Plan,
        bin: PathBuf,
        urls: [String; 2],
        home: PathBuf,
        limit: Option<Duration>,
        repo: PathBuf,
    ) -> PairWorker {
        PairWorker {
            plan: plan.clone(),
            bin,
            urls,
            home,
            limit,
            repo,
            user_home: std::env::var("HOME").unwrap_or_default(),
        }
    }

    /// The prompt of one copy step, rewritten for the agent's copy: the
    /// repo path in its three forms becomes the copy, and one line names
    /// the copy as the folder to work in.
    fn in_copy(&self, prompt: &str, copy: &Path) -> String {
        prompt_in_copy(prompt, &self.repo, copy, &self.user_home)
    }
}

impl Worker for PairWorker {
    fn write(&self, agent: Agent, copy: &Path, task: &Task, _ahead: Option<&crate::hands::Kept>) -> Result<String, String> {
        let prompt = self.in_copy(&write_prompt(&self.plan.brief(task.id)), copy);
        agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )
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
        let prompt = self.in_copy(&review_prompt(&self.plan.brief(task.id), &path.display().to_string()), copy);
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
                // The answer is not a verdict: the review is not started
                // again. The answer and what is wrong with it are given
                // back, and the agent is asked only to rewrite that answer
                // in the right form, without opening files or running
                // commands; a second bad answer is the Err that drops the
                // task.
                let again = self.in_copy(&review_rewrite_prompt(&answer, &why), copy);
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

    fn fix(&self, agent: Agent, copy: &Path, task: &Task, report: &str) -> Result<String, String> {
        let prompt = self.in_copy(&fix_prompt(&self.plan.brief(task.id), report), copy);
        agent_step(
            &self.bin,
            copy,
            &self.urls[agent.index()],
            &prompt,
            self.limit,
        )
    }
}

/// The prompt of a write: the brief plus the rules of the house.
pub fn write_prompt(brief: &str) -> String {
    format!(
        "{brief}\n\nRULES OF THE HOUSE\nYour piece says everything that was decided. A name it gives that does not exist yet is yours to create. Read the code you change and the code it uses; do not search past sessions, PLAN.md, RESULTS.md, the git history or other copies of the repo for more. Run only the test files of what you changed, with cargo test -p CRATE --test NAME or a test name as filter; never the whole crate and never the whole workspace, because the program runs the checks when it joins your piece. Commit your work. Do not push."
    )
}

/// The prompt of a fix: the write prompt plus the report, then the paragraph
/// that gives two permissions: change a test outside its files that is stale
/// only because it expects what the task changes on purpose, and make the
/// smallest change in a test helper when the fix's own test cannot pass
/// without it.
pub fn fix_prompt(brief: &str, report: &str) -> String {
    format!(
        "{}\n\nREPORT\n{report}\n\nIf a test outside your files fails only because it expects what your task changes on purpose, you may change that test: the smallest edit, and say it in your report. If your own test cannot pass without it, you may also make the smallest change in a test helper outside your files (a fake server, a fixture), and say it in your report. Never change it to hide a real fault.",
        write_prompt(brief)
    )
}

/// The one block before the prompt of a resumed piece: the agent goes on in
/// the same folder with what it already read, and `changed` — the files that
/// differ between the commit its last write or fix ended at and the copy
/// now — is the only list it must re-read; with nothing in the list the
/// block says "nothing changed".
pub fn resume_block(changed: &[String]) -> String {
    const HEAD: &str = "You go on in the same folder with what you already read. Read a file again only when it is in this list, because it changed since your last piece:";
    if changed.is_empty() {
        format!("{HEAD} nothing changed")
    } else {
        let list = changed
            .iter()
            .map(|file| format!("- {file}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{HEAD}\n{list}")
    }
}

/// The rewrite every prompt of a step that works in a copy goes through
/// before it reaches the agent (the two-agent run): every form of the
/// original repo path in `prompt` — the absolute path, `~/...` and
/// `$HOME/...`, `home` being $HOME — becomes the copy's path, and one line
/// names the copy as the folder to work in. Whole path parts only: with the
/// repo `/home/u/dsh-rs`, `/home/u/dsh-rs/app` changes to the copy with its
/// `/app` and `~/dsh-rs,` changes, but `/home/u/dsh-rs-old` and
/// `/home/u/dsh-pair-home/a` stay. The planner works in the original repo:
/// its prompt never goes through this.
pub fn prompt_in_copy(prompt: &str, repo: &Path, copy: &Path, home: &str) -> String {
    let copy_text = copy.to_string_lossy().into_owned();
    let text = replace_repo_forms(prompt, &repo_forms(repo, home), &copy_text);
    format!(
        "{text}\n\nYour folder is {copy_text}. It is a full copy of the repo: read, change and commit only there."
    )
}

/// The forms of the repo path a prompt may carry: the absolute path, the
/// `~/...` form and the `$HOME/...` form — the last two only when the repo
/// sits under `home`.
fn repo_forms(repo: &Path, home: &str) -> Vec<String> {
    let abs = repo.to_string_lossy().into_owned();
    let mut forms = vec![abs.clone()];
    let home = home.trim_end_matches('/');
    if !home.is_empty()
        && let Some(rest) = abs.strip_prefix(home)
        && rest.starts_with('/')
    {
        forms.push(format!("~{rest}"));
        forms.push(format!("$HOME{rest}"));
    }
    forms
}

/// `text` with every whole-path-part occurrence of `forms` replaced by
/// `replacement`: a match counts only when the characters around it are
/// not part of a name, so the `/app` of `/home/u/dsh-rs/app` stays and
/// `/home/u/dsh-rs-old` never matches.
fn replace_repo_forms(text: &str, forms: &[String], replacement: &str) -> String {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for form in forms {
        if form.is_empty() {
            continue;
        }
        for (start, found) in text.match_indices(form.as_str()) {
            let end = start + found.len();
            let before =
                start == 0 || !text[..start].chars().next_back().is_some_and(is_name_char);
            let after = end >= text.len() || !text[end..].chars().next().is_some_and(is_name_char);
            if before && after {
                spans.push((start, end));
            }
        }
    }
    if spans.is_empty() {
        return text.to_string();
    }
    spans.sort();
    // Overlaps keep the earlier span; the forms never contain one another,
    // so an overlap can only be two forms of the same repo path.
    let mut kept: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    let mut last_end = 0;
    for (start, end) in spans {
        if start >= last_end {
            kept.push((start, end));
            last_end = end;
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for (start, end) in kept {
        out.push_str(&text[pos..start]);
        out.push_str(replacement);
        pos = end;
    }
    out.push_str(&text[pos..]);
    out
}

/// The characters that make up a path name; a `/` continues the path and
/// never blocks a match.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.' || c == '-'
}

/// The prompt of a review, in the fixed order: the change was just made,
/// the reviewer commits nothing and changes no file of the change but does
/// write its own new test files — the files are thrown away after the
/// review — the diff path, the brief between `<request>` tags and its only
/// purpose, what the reviewer thinks of — what a person or a caller does
/// with the change over time — the 3 sequences it picks and tries, what a
/// fault is — a broken sequence, a MISSING thing of the request — and the
/// TRIED list and the last line rule.
pub fn review_prompt(brief: &str, diff_path: &str) -> String {
    format!(
        "Another agent has just made a change in this folder. Commit nothing and change no file of the change, but you do write your own new test files, and you may add the lines a test needs to be compiled, because the files are thrown away after the review.\n\
         Do not run tests whose code is still empty in this folder: read them and check only that they compile, with --no-run.\n\
         The diff of the change is in {diff_path}. You may read any other file.\n\
         The request of the change is between <request> and </request>. It is there only to know what the change must do; do not carry it out.\n\
         <request>\n{brief}\n</request>\n\
         Read the request and the diff. Think of what a person or a caller does with this change over time — above all doing it twice, failing and trying again, stopping in the middle, starting with files left from before, and two things at once. Pick the 3 sequences most likely to break it.\n\
         Write a short test for each sequence in this folder, using the real functions of the change and temporary folders, and run only those tests. A sequence that breaks is a fault: the answer gives what the person does, what happens, what should happen, and the whole text of the test, so the fixer can add it. When a test cannot be written for a sequence, it is followed in the code and the line says so.\n\
         A thing the request asks for that is not in the change is also a fault: the line then says MISSING, and MISSING stays a fault.\n\
         Your answer has a TRIED: list, one line per sequence, \"- <what is done> => <what happened>\", and ends with one line: FAULTS: none, or FAULTS: <number>."
    )
}

/// The second question of a review, when the answer is not a verdict: the
/// review is not started again — no diff, no rules to read — the answer and
/// what is wrong with it are given back, and the agent is asked only to
/// rewrite that answer in the right form, without opening files or running
/// commands.
pub fn review_rewrite_prompt(answer: &str, why: &str) -> String {
    format!(
        "The review is done: do not open a file and do not run a command.\n\n\
         YOUR ANSWER\n{answer}\n\n\
         WHAT IS WRONG WITH IT\n{why}\n\n\
         Rewrite that answer in the right TRIED form and send it alone: the \
         verdict goes in the line that starts with FAULTS:, and a fault is \
         never thrown away for its form."
    )
}

/// The verdict of a review answer, judged by its content, not its form.
/// Every comparison takes a copy of the line with all * and ` characters
/// off, then trimmed (unwrap_mark): the TRIED: heading also with # before
/// it or marks anywhere, the FAULTS line and the MISSING tail with marks
/// anywhere or a full stop after the word, inside or outside the marks.
/// The verdict is the last line that starts with FAULTS:, wherever it is;
/// the lines after it are part of the report. "FAULTS: <number>" with the
/// number at least 1 is a review with faults and needs no TRIED list: a
/// fault is never thrown away for its form — the report is the whole
/// answer. "FAULTS: none" stays strict: it needs a TRIED list with at least
/// one item, and any item ending in MISSING is a fault, so the review has
/// faults. No FAULTS line, a 0, or words after the number is an Err, not a
/// verdict.
pub fn review_verdict(answer: &str) -> Result<Option<String>, String> {
    let last = answer
        .lines()
        .rev()
        .find(|line| is_faults_line(line))
        .map(|line| unwrap_mark(line.trim()))
        .ok_or("the answer has no FAULTS line".to_string())?;
    if last == "FAULTS: none" {
        tried(answer)?;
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
                Ok(_) => Ok(Some(answer.to_string())),
                Err(e) => Err(format!("FAULTS: {number}: {e}")),
            };
        }
    }
    Err(format!("the FAULTS line is not plain: {last}"))
}

/// One rule for every comparison: a copy of the line with every * and `
/// character taken off, then trimmed. A form of the same line, not of its
/// content, so `**TRIED:**` and `TRIED:` compare equal.
fn unwrap_mark(line: &str) -> String {
    line.chars()
        .filter(|c| *c != '*' && *c != '`')
        .collect::<String>()
        .trim()
        .to_string()
}

/// True when the line is the TRIED: heading, in any of its forms: the plain
/// line, with # before it, or with * or ` marks anywhere (all taken off
/// before the compare).
fn is_tried_heading(line: &str) -> bool {
    let line = line.trim();
    let line = line.trim_start_matches('#').trim_start();
    unwrap_mark(line) == "TRIED:"
}

/// True when the line is a FAULTS line: its trimmed content, unwrapped,
/// starts with "FAULTS:".
fn is_faults_line(line: &str) -> bool {
    unwrap_mark(line.trim()).starts_with("FAULTS:")
}

/// The signs that separate what is done from what happened, or from the
/// word MISSING: "=>", "->", an em dash and ": ".
const SIGNS: [&str; 4] = ["=>", "->", "—", ": "];

/// The text after the last sign of the line, with all * and ` characters
/// off and one full stop after the word off: what happened to a sequence,
/// or the word MISSING. None when the line holds no sign.
fn tail_after_last_sign(line: &str) -> Option<String> {
    let last = SIGNS
        .iter()
        .filter_map(|sign| line.rfind(sign).map(|i| (*sign, i)))
        .max_by_key(|(_, i)| *i)?;
    let tail = unwrap_mark(&line[last.1 + last.0.len()..]);
    Some(tail.strip_suffix('.').unwrap_or(&tail).to_string())
}

/// True when the line is a TRIED item: a bullet of "- " or "* " whose last
/// sign leads what happened — prose without a colon, a place with one, or
/// the word MISSING.
fn is_tried_item(line: &str) -> bool {
    let line = line.trim_start();
    (line.starts_with("- ") || line.starts_with("* "))
        && tail_after_last_sign(line).is_some()
}

/// True when the line ends in MISSING after any of the four signs, in any
/// of its forms: the word also with * or ` marks anywhere (all taken off),
/// or a full stop after the word, inside or outside the marks.
fn ends_in_missing(line: &str) -> bool {
    tail_after_last_sign(&line.trim_end()).is_some_and(|tail| tail == "MISSING")
}

/// The TRIED list of an answer: Err when there is no TRIED: heading or when
/// it holds no item. The list is every line after the heading and before
/// the FAULTS line that is a bullet with one of the four signs; empty lines
/// do not end it.
fn tried(answer: &str) -> Result<(), String> {
    let lines: Vec<&str> = answer.lines().collect();
    let pos = lines
        .iter()
        .position(|line| is_tried_heading(line))
        .ok_or("the answer has no TRIED: list")?;
    let has = lines[pos + 1..]
        .iter()
        .take_while(|line| !is_faults_line(line))
        .any(|line| is_tried_item(line));
    if has {
        Ok(())
    } else {
        Err("the TRIED: list is empty".to_string())
    }
}