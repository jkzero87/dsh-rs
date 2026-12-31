//! dsh-pair plan: one big goal split into tasks, read from JSON, checked,
//! measured and turned into a [`Board`](crate::Board). No model call lives
//! here: [`Plan::parse`] checks what a model wrote and returns every fault
//! it finds, so the model can read them and correct its own plan.
//!
//! The id of a task is its place in the list, from 0. A task may carry an
//! "id" field, its place in the list: [`Plan::parse`] takes plans whose ids
//! are 0, 1, 2... in list order as they are, and plans whose ids are 1, 2,
//! 3... in list order by dropping 1 from every need and prove. Ids missing,
//! repeated or out of order are one fault, and so is a need or prove of 0 in
//! a plan numbered from 1. After this step every id is None, so the rest of
//! the code and the written plan.json stay as today. `needs` may be missing
//! (empty), `review` may be missing (false), `gives` may be missing (empty),
//! `proves` may be missing (none) and unknown fields are a fault.
//!
//! A task may `prove` another one: it writes the tests of the task it proves,
//! from the signatures the proved task leaves. The proved task must be a
//! lower id, must not be in `needs`, must not prove another task itself, must
//! not share a file with the proving task and must say what it gives.

use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::{Board, BoardError};

/// One task of a plan.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlanTask {
    /// The place of this task in the list; [`Plan::parse`] checks it and
    /// sets every id to None after, so it is never written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<usize>,
    pub title: String,
    pub request: String,
    pub files: Vec<String>,
    /// Lower ids that must exist before this task; empty when missing.
    #[serde(default)]
    pub needs: Vec<usize>,
    pub minutes: f64,
    /// Whether the other agent reviews it; false when missing.
    #[serde(default = "default_review")]
    pub review: bool,
    /// The exact names and signatures the task leaves for the tasks that
    /// need it; empty when missing.
    #[serde(default)]
    pub gives: String,
    /// The id of the task whose code this task tests; none when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proves: Option<usize>,
}

fn default_review() -> bool {
    false
}

/// One big goal split into tasks.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub goal: String,
    pub tasks: Vec<PlanTask>,
}

impl Plan {
    /// Reads the JSON text and checks it. On success the plan; on failure
    /// every fault found, each one a short sentence that names the task id,
    /// so a model can read them to correct its plan. Broken JSON is one
    /// fault with the parser's own message.
    pub fn parse(text: &str) -> Result<Plan, Vec<String>> {
        let mut plan: Plan = serde_json::from_str(text).map_err(|e| vec![e.to_string()])?;
        // The ids of the tasks, before every other check. A task may carry
        // an "id" field, its place in the list. No task has an id, or the
        // ids are 0, 1, 2... in list order: as today, the ids are the places
        // and needs and proves count from 0. The ids are 1, 2, 3... in list
        // order: drop 1 from every need and prove; a need or prove of 0 is
        // not converted, one fault. Anything else: one fault asking for the
        // ids 0, 1, 2... in list order. Then every id is None, so the rest
        // of the code and the written plan.json stay as today.
        let ids: Vec<Option<usize>> = plan.tasks.iter().map(|t| t.id).collect();
        if ids.iter().all(Option::is_none) {
            // No task has an id: as today.
        } else if ids.iter().enumerate().all(|(pos, id)| *id == Some(pos)) {
            // The ids are 0, 1, 2... in list order: as today.
        } else if ids.iter().enumerate().all(|(pos, id)| *id == Some(pos + 1)) {
            if plan.tasks.iter().any(|t| t.needs.contains(&0) || t.proves == Some(0)) {
                return Err(vec!["the ids start at 1 but a task points to 0".to_string()]);
            }
            for task in &mut plan.tasks {
                for need in &mut task.needs {
                    *need -= 1;
                }
                if let Some(p) = task.proves {
                    task.proves = Some(p - 1);
                }
            }
        } else {
            return Err(vec![
                "write the ids 0, 1, 2... in list order, one per task".to_string(),
            ]);
        }
        for task in &mut plan.tasks {
            task.id = None;
        }
        let mut faults = Vec::new();
        if plan.tasks.is_empty() {
            faults.push("no tasks".to_string());
        }
        for (id, task) in plan.tasks.iter().enumerate() {
            check_task(id, task, &mut faults);
        }
        // A task that another task needs must say what it gives: one fault on
        // the needed task, naming the tasks that need it. A need that is not a
        // lower id already has its fault and does not count here.
        let mut needers: Vec<Vec<usize>> = vec![Vec::new(); plan.tasks.len()];
        for (id, task) in plan.tasks.iter().enumerate() {
            for need in &task.needs {
                if *need < id {
                    needers[*need].push(id);
                }
            }
        }
        for (id, tasks) in needers.iter().enumerate() {
            if !tasks.is_empty() && plan.tasks[id].gives.trim().is_empty() {
                let list = tasks
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                faults.push(format!(
                    "task {id}: tasks {list} need it but it does not say what it gives"
                ));
            }
        }
        // The faults of proves, one per proving task in id order: the proved
        // task must be a lower id, must not be in needs, must not prove
        // another task itself, and must not share a file with this one. The
        // proving task also needs every task the proved task needs that
        // shares a file with it. A prove that is not a lower id already has
        // its fault and the other checks of that task are skipped.
        for (id, task) in plan.tasks.iter().enumerate() {
            let Some(n) = task.proves else {
                continue;
            };
            if n >= id {
                faults.push(format!("task {id}: proves {n} is not a lower id"));
                continue;
            }
            if task.needs.contains(&n) {
                faults.push(format!("task {id}: proves {n} is also in needs"));
            }
            if plan.tasks[n].proves.is_some() {
                faults.push(format!("task {id}: task {n} proves another task"));
            }
            for file in task.files.iter().filter(|f| plan.tasks[n].files.contains(f)) {
                faults.push(format!("task {id}: shares file {file} with task {n}"));
            }
            // The proving task writes the tests of the proved one from the
            // signatures alone, in a copy without what the proved task needs:
            // when the proved task needs a task that shares a file with it,
            // the proving task needs that task too, or the tests start
            // without the file and do not compile. One fault per missing
            // need, in id order.
            let mut needs = plan.tasks[n].needs.clone();
            needs.sort_unstable();
            for u in needs {
                if !task.needs.contains(&u)
                    && plan.tasks[u]
                        .files
                        .iter()
                        .any(|f| plan.tasks[n].files.iter().any(|g| f == g))
                {
                    faults.push(format!(
                        "task {id}: proves {n} but does not need task {u}, which leaves the files of {n}"
                    ));
                }
            }
        }
        // Only one task may prove a task, and a task that another task proves
        // must say what it gives, the way a task that another task needs must:
        // one fault on the proved task, naming the tasks that prove it.
        let mut provers: Vec<Vec<usize>> = vec![Vec::new(); plan.tasks.len()];
        for (id, task) in plan.tasks.iter().enumerate() {
            if let Some(n) = task.proves
                && n < id
            {
                provers[n].push(id);
            }
        }
        for (id, tasks) in provers.iter().enumerate() {
            if tasks.len() > 1 {
                let list = tasks
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                faults.push(format!(
                    "task {id}: tasks {list} prove it, only one may"
                ));
            }
            if !tasks.is_empty() && plan.tasks[id].gives.trim().is_empty() {
                let list = tasks
                    .iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                faults.push(format!(
                    "task {id}: tasks {list} prove it but it does not say what it gives"
                ));
            }
        }
        if faults.is_empty() {
            Ok(plan)
        } else {
            Err(faults)
        }
    }

    /// One [`Board::add`] per task, in order, and then [`Board::set_proves`]
    /// for every task that proves one.
    pub fn board(&self) -> Result<Board, BoardError> {
        let mut board = Board::new();
        for task in &self.tasks {
            board.add(
                &task.title,
                task.files.clone(),
                task.needs.clone(),
                task.review,
            )?;
        }
        for (id, task) in self.tasks.iter().enumerate() {
            if let Some(n) = task.proves {
                board.set_proves(id, n)?;
            }
        }
        Ok(board)
    }

    /// The text an agent gets to do task `id`: labelled parts in a fixed
    /// order, one empty line between parts; a part with nothing to say is
    /// left out. The two give parts have different headings, so they cannot
    /// be mixed up: "ALREADY DONE BY OTHER TASKS" lists what the task
    /// receives from the tasks it needs, "YOU MUST LEAVE" lists what it
    /// must leave itself. A task that proves another is told the code of
    /// that task is written now from the same signatures, that every test
    /// carries the sentence it checks, and a task that is proved is told
    /// which test file to leave alone.
    pub fn brief(&self, id: usize) -> String {
        let task = &self.tasks[id];
        let mut parts: Vec<String> = Vec::new();
        parts.push(format!("GOAL OF THE WHOLE PLAN\n{}", self.goal));
        parts.push(format!("YOUR TASK: {}\n{}", task.title, task.request));
        if !task.files.is_empty() {
            let files = task
                .files
                .iter()
                .map(|file| format!("- {file}"))
                .collect::<Vec<_>>()
                .join("\n");
            parts.push(format!(
                "YOUR FILES\n{files}\nChange only these files. Another agent may be changing the others right now."
            ));
        }
        // A task that proves this one writes its tests right now: name its
        // files and leave them alone.
        if let Some(t) = (0..self.tasks.len()).find(|t| self.tasks[*t].proves == Some(id)) {
            let files = self.tasks[t].files.join(", ");
            parts.push(format!(
                "THE TESTS OF THIS TASK\nAnother agent is writing the tests of this task right now, in {files}. Leave {files} alone: do not write or change them."
            ));
        }
        if !task.needs.is_empty() {
            let mut done = String::from(
                "ALREADY DONE BY OTHER TASKS\nUse these names and signatures exactly as written:",
            );
            for need in &task.needs {
                let other = &self.tasks[*need];
                // One line per needed task: the first line carries the
                // title, the lines after it are indented two spaces.
                let mut lines = other.gives.lines();
                let first = lines.next().unwrap_or("");
                let gives = std::iter::once(format!("- {}: {}", other.title, first))
                    .chain(lines.map(|line| format!("  {line}")))
                    .collect::<Vec<_>>()
                    .join("\n");
                done.push_str(&format!("\n{gives}"));
            }
            parts.push(done);
        }
        // A task that proves another: its title, request and gives, and the
        // rules of the tests.
        if let Some(n) = task.proves {
            let other = &self.tasks[n];
            parts.push(format!(
                "ANOTHER AGENT WRITES THE CODE\nAnother agent is writing the code of task {n} right now, from the same signatures.\nTask {n}: {}\n{}\nThe signatures it leaves:\n{}\nWrite the tests of task {n}: they must compile and check what its request promises, not how it works inside. While the functions of task {n} are still empty in this folder, do not run these tests, even if your task says to run them: check only that they compile, with the same cargo test command plus --no-run. The program runs them when the code and the tests are joined. If the code of task {n} is already in this folder, run them. Never write the code of task {n}. Every test has a short comment with the sentence of the request or the gives it checks. A behaviour the text does not promise is not tested.",
                other.title, other.request, other.gives
            ));
        }
        if !task.gives.trim().is_empty() {
            parts.push(format!(
                "YOU MUST LEAVE\n{}\nOther tasks are written against these names and signatures. Leave them exactly as written.",
                task.gives
            ));
        }
        parts.join("\n\n")
    }

    /// The measure of the plan. Minutes are writing only: reviews and joins
    /// are not counted.
    pub fn measure(&self) -> Measure {
        let total: f64 = self.tasks.iter().map(|t| t.minutes).sum();
        // ends[id] is the longest chain of minutes that ends at task id: a
        // task waits for every lower id that it needs or that shares a file
        // with it, so a chain is a path where each task waits for the one
        // before it. On a tie the chain with the lower ids wins.
        let mut ends: Vec<(f64, Vec<usize>)> = Vec::with_capacity(self.tasks.len());
        for (id, task) in self.tasks.iter().enumerate() {
            let mut best: Option<(f64, Vec<usize>)> = None;
            for u in 0..id {
                if waits(u, task, &self.tasks[u]) {
                    let (sum, mut chain) = ends[u].clone();
                    chain.push(id);
                    let cand = (sum + task.minutes, chain);
                    if best.as_ref().is_none_or(|b| better(&cand, b)) {
                        best = Some(cand);
                    }
                }
            }
            match best {
                Some(pair) => ends.push(pair),
                None => ends.push((task.minutes, vec![id])),
            }
        }
        let (longest, chain) = ends
            .into_iter()
            .reduce(|a, b| if better(&b, &a) { b } else { a })
            .unwrap_or((0.0, Vec::new()));
        // The most that two agents can gain.
        let best = total / longest.max(total / 2.0);
        // The files that 3 or more tasks touch, with how many, most first,
        // then by name.
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for task in &self.tasks {
            let mut seen: HashSet<&str> = HashSet::new();
            for file in &task.files {
                if seen.insert(file.as_str()) {
                    *counts.entry(file.as_str()).or_insert(0) += 1;
                }
            }
        }
        let mut hubs: Vec<(String, usize)> = counts
            .into_iter()
            .filter(|(_, count)| *count >= 3)
            .map(|(file, count)| (file.to_string(), count))
            .collect();
        hubs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Measure {
            total,
            longest,
            chain,
            best,
            hubs,
        }
    }
}

/// The prompt with the answer and the faults sent back, and the correction
/// ask: the one append [`crate::plancmd`] and [`crate::gocmd`] use.
pub(crate) fn append_fault(prompt: &str, answer: &str, why: &str) -> String {
    format!(
        "{prompt}\n\nYOUR ANSWER\n{answer}\n\nFAULTS\n{why}\n\n\
         Task numbers in the faults count from 0: task 0 is the first task of the list.\n\
         Correct the whole plan and answer with the whole plan again, in the same form."
    )
}

/// What [`Plan::measure`] says. Minutes are writing only: reviews and joins
/// are not counted.
#[derive(Debug, Clone, PartialEq)]
pub struct Measure {
    /// The sum of all the minutes.
    pub total: f64,
    /// The most minutes along one chain of tasks that wait for each other.
    pub longest: f64,
    /// The ids of that chain, in order; on a tie, the chain with the lower
    /// ids.
    pub chain: Vec<usize>,
    /// The most that two agents can gain: `total / max(longest, total / 2)`.
    pub best: f64,
    /// The files that 3 or more tasks touch, with how many, most first,
    /// then by name.
    pub hubs: Vec<(String, usize)>,
}

/// True when task `task` waits for task `u` (u lower than its id): it needs
/// `u` or shares a file with `other`, the task of id `u`.
fn waits(u: usize, task: &PlanTask, other: &PlanTask) -> bool {
    task.needs.contains(&u)
        || task
            .files
            .iter()
            .any(|f| other.files.iter().any(|g| f == g))
}

/// True when chain candidate `a` is the better one: more minutes, and on a
/// tie the chain with the lower ids.
fn better(a: &(f64, Vec<usize>), b: &(f64, Vec<usize>)) -> bool {
    a.0 > b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// Every fault of task `id`, in field order.
fn check_task(id: usize, task: &PlanTask, faults: &mut Vec<String>) {
    let mut note = |msg: String| faults.push(format!("task {id}: {msg}"));
    if task.title.trim().is_empty() {
        note("empty title".to_string());
    }
    if task.request.trim().is_empty() {
        note("empty request".to_string());
    }
    if task.files.is_empty() {
        note("no files".to_string());
    }
    let mut seen_files: HashSet<String> = HashSet::new();
    for (j, file) in task.files.iter().enumerate() {
        let mut plain: Option<String> = None;
        if file.is_empty() {
            note(format!("file {j} is empty"));
        } else if Path::new(file).is_absolute() {
            note(format!("file {j} is absolute"));
        } else if Path::new(file)
            .components()
            .any(|c| c == Component::ParentDir)
        {
            note(format!("file {j} has a .. part"));
        } else if file.contains('\\') {
            note(format!("file {j} \"{file}\" is not plain relative"));
        } else {
            plain = plain_form(file);
            match &plain {
                None => note(format!("file {j} \"{file}\" is not plain relative")),
                Some(plain) => {
                    if plain != file {
                        note(format!(
                            "file {j} \"{file}\" must be written \"{plain}\""
                        ));
                    }
                }
            }
        }
        // The same file seen once under another spelling counts as twice.
        let key = plain.unwrap_or_else(|| file.to_string());
        if !seen_files.insert(key) {
            note(format!("file {j} appears twice"));
        }
    }
    let mut seen_needs: HashSet<usize> = HashSet::new();
    for need in &task.needs {
        if *need >= id {
            note(format!("need {need} is not a lower id"));
        }
        if !seen_needs.insert(*need) {
            note(format!("need {need} appears twice"));
        }
    }
    if !task.minutes.is_finite() || task.minutes <= 0.0 {
        note(format!(
            "minutes {} must be finite and above 0",
            task.minutes
        ));
    }
}

/// The plain relative form of `file`: the parts that are not empty and not
/// ".", joined with "/". None when there is no plain form: a backslash (a
/// legal character of a name, so it cannot be removed) or nothing left. The
/// text itself is checked, because `Path::components` hides these parts.
fn plain_form(file: &str) -> Option<String> {
    if file.contains('\\') {
        return None;
    }
    let kept: Vec<&str> = file
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if kept.is_empty() {
        return None;
    }
    Some(kept.join("/"))
}