//! gocmd — the `go` subcommand: the goal planned and run without stopping,
//! over the [`crate::wire`] wire: stdout carries only the wire, one JSON
//! object per line, everything else goes to stderr. [`cmd`] is the
//! subcommand; [`build_final_text`] is the end text of the run, from the
//! plan, the [`crate::pair::Summary`], the checks, the minutes and the
//! reason it stopped; [`go_home`] is the home folder the run works in:
//! `explicit` when given, else the default home of `home_env` ($HOME), as
//! [`crate::defaults::default_go_home`] names it.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::BufRead;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Agent;
use crate::checks::sandbox_check;
use crate::defaults;
use crate::hands::{Check, Hands, Kept, checks_to_run};
use crate::kit;
use crate::pair::{Event, Summary, Worker};
use crate::plan::{Measure, Plan, append_fault};
use crate::serve_client::{Nudge, ServeStep, SessionUse, serve_step, serve_step_in};
use crate::states::States;
use crate::worker::{
    fix_prompt, prompt_in_copy, resume_block, review_prompt, review_rewrite_prompt, review_verdict,
    write_prompt,
};
use crate::wire::{InLine, OutLine, out_line_json, parse_in_line};

const USAGE: &str =
    "usage: dsh-pair go [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] \"GOAL\"";

const PROMPT: &str = include_str!("cut_prompt.txt");

/// The coverage check prompt: every part of the request must have a task
/// whose request says to do it.
const COVER_PROMPT: &str = include_str!("cover_prompt.txt");

/// The work-ahead prompt: what the free agent does while the other agent
/// writes a piece. [`ahead_prompt`] fills its {CARD} and {WAITING}.
const AHEAD_PROMPT: &str = include_str!("ahead_prompt.txt");

/// The go-only addition to the planner prompt: the question case. `plan`
/// keeps its prompt as it is; only `go` carries this.
const GO_EXTRA: &str = "\
A QUESTION OR NO WORK
When the request is a question, or needs no change in files, do not cut: read what is needed and answer {\"answer\": TEXT}, where TEXT is the whole answer for the person, in the language of the request. Never put TASK lines inside it.";

/// The limit of one planner call: 30 minutes, as [`crate::plancmd`].
const PLANNER_LIMIT: Duration = Duration::from_secs(30 * 60);

/// The limit of one coverage check: 3 minutes.
const COVER_LIMIT: Duration = Duration::from_secs(3 * 60);

/// The alarm of a piece (a write or a fix, never a review): once the step
/// has run for `NUDGE_AFTER`, or the context "total" of its `context/parts`
/// events has grown by `NUDGE_TOKENS` since the first one of the step, one
/// steer carries [`NUDGE_TEXT`] to the agent — once per step, and never
/// before the prompt was sent.
const NUDGE_AFTER: Duration = Duration::from_secs(300);
const NUDGE_TOKENS: u64 = 60_000;
const NUDGE_TEXT: &str = "This piece has run too long. Finish now: keep what works, make its tests pass, commit it, and end with a line that starts with LEFT: and says what is not done, or \"LEFT: nothing\" when all is done. Start nothing new.";

/// The reason the wire carries when SIGTERM stopped the run.
const STOP_REASON: &str = "stopped by SIGTERM";

/// The stop flag: the SIGTERM handler raises it, the planner loop, the
/// serve steps and the monitor thread read it.
static STOPPED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(signum: i32, handler: unsafe extern "C" fn(i32)) -> usize;
}

/// The SIGTERM handler: it does the one thing a handler may do, raise the
/// stop flag. The monitor thread does the rest.
unsafe extern "C" fn on_term(_signo: i32) {
    STOPPED.store(true, Ordering::SeqCst);
}

/// Installs the SIGTERM handler and the monitor: while the run goes the
/// monitor sleeps; on the signal it kills the groups of the children that
/// run now, so their steps end and the final line can go.
fn install_term() {
    // 15 is SIGTERM on Linux; there is no libc here to take it from.
    unsafe {
        signal(15, on_term);
    }
    thread::spawn(|| {
        while !STOPPED.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(25));
        }
        kill_child_groups();
    });
}

/// Kills the process group of every direct child: the serve children are
/// spawned in groups of their own (serve_step sets process_group(0)), so
/// the group kill takes the child and everything it spawned.
fn kill_child_groups() {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let pid = entry
            .file_name()
            .to_string_lossy()
            .parse::<u32>()
            .unwrap_or(0);
        if pid == 0 || pid == me {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        // The ppid is the fourth field of stat; comm may hold spaces and
        // parentheses, so the fields are read after the last ')'.
        let Some(close) = stat.rfind(')') else {
            continue;
        };
        let mut fields = stat[close + 1..].split_whitespace();
        let _state = fields.next();
        if fields.next().and_then(|p| p.parse::<u32>().ok()) == Some(me) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

/// One line of the wire, compact JSON on stdout.
fn emit(line: &OutLine) {
    println!("{}", out_line_json(line));
}

/// The word of an agent on the wire.
fn word(agent: Agent) -> &'static str {
    match agent {
        Agent::A => "A",
        Agent::B => "B",
    }
}

/// The stop reason when the flag is raised, the error as it is when not.
fn stop_or(e: String) -> String {
    if STOPPED.load(Ordering::SeqCst) {
        STOP_REASON.to_string()
    } else {
        e
    }
}

/// An early failure — one that ends the run before its first wire line —
/// also emits a final line carrying the reason: the chat shows it in plain
/// words, not only that the run failed. The Err still ends the program.
fn early(text: String) -> Result<(), String> {
    emit(&OutLine::Final {
        ok: false,
        text: text.clone(),
    });
    Err(text)
}

pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let (repo, home_arg, bin, url_a, url_b, goal) = parse(&args)?;
    let repo = Path::new(&repo);
    let exe = current_exe()?;
    let home = go_home(std::env::var("HOME").ok(), &exe, repo, home_arg)?;
    install_term();
    let start = Instant::now();
    // The engines must answer, before anything is spent: as `run` does.
    let mut missing: Vec<String> = Vec::new();
    for (name, url) in [("A", &url_a), ("B", &url_b)] {
        if let Some(target) = http_target(url)
            && let Err(e) = connect(&target)
        {
            missing.push(format!("no engine for {name} at {url}: {e}"));
        }
    }
    if !missing.is_empty() {
        return early(format!(
            "{}; start it with tools/manifiestate_two",
            missing.join("; ")
        ));
    }
    // The main repo must be on branch main with no changes in tracked files.
    let branch = git(repo, &["branch", "--show-current"])?;
    if branch.trim() != "main" {
        return early(format!(
            "the main repo is not on branch main: it is on {}",
            branch.trim()
        ));
    }
    let status = git(repo, &["status", "--porcelain"])?;
    let changes: Vec<String> = status
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line[3..].to_string())
        .collect();
    if !changes.is_empty() {
        return early(format!(
            "the main repo has changes in tracked files: {}",
            changes.join(", ")
        ));
    }
    let (file_checks, file_limit, ahead) = defaults::read_checks(repo)?;
    let early = defaults::read_early(repo)?;
    let file_after = defaults::read_after(repo)?;
    let limit_min = file_limit.unwrap_or(defaults::DEFAULT_LIMIT_MIN);
    // The head main has at the start of the run: the "after" commands choose
    // by the files between this and main at the end.
    let main_at_start = git(repo, &["rev-parse", "main"])?;
    // Nothing of the run is spent until the repo is right: the home is made
    // and the lock taken only after the checks above, and still before
    // planning, so a failed go leaves no home behind. One go at a time in a
    // home: a second go in the same home refuses with an error on stderr and
    // no wire.
    std::fs::create_dir_all(&home).map_err(|e| format!("cannot make {}: {e}", home.display()))?;
    let _lock = Lock::take(&home)?;
    // The incoming approvals of the wire: a thread reads stdin until it ends.
    let approvals = Arc::new(Approvals::default());
    {
        let approvals = Arc::clone(&approvals);
        thread::spawn(move || stdin_reader(approvals));
    }
    // The plan: a goal already divided into TASK blocks plans itself in
    // [`crate::direct`] — no planner call and no coverage check — and
    // goes straight to the run below. Ok(None) leaves the goal to
    // plan_phase; an Err stops at once — nothing was started — and the
    // match below ends the run with the fault.
    let planned = match crate::direct::plan(&goal, repo) {
        Ok(Some(plan)) => Ok(Planned::Plan(plan, Vec::new())),
        Ok(None) => plan_phase(repo, &bin, &url_a, &url_b, &home, &goal, &approvals),
        Err(why) => Err(format!(
            "the divided request has a broken line, nothing was started: {why}"
        )),
    };
    let planned = match planned {
        Ok(planned) => planned,
        Err(e) => {
            let text = stop_or(e);
            emit(&OutLine::Final {
                ok: false,
                text: text.clone(),
            });
            return Err(text);
        }
    };
    let (plan, uncovered) = match planned {
        Planned::Answer(text) => {
            // The planner answered with a text, not a plan: go ends with
            // the text and no run.
            emit(&OutLine::Final { ok: true, text });
            return Ok(());
        }
        Planned::Plan(plan, missing) => (plan, missing),
    };
    emit(&OutLine::Plan(
        serde_json::to_value(&plan).unwrap_or(Value::Null),
    ));
    // What the pieces left undone: the LEFT lines of the Ok answers of the
    // writes and fixes, by task id, shared with the run as `states` is.
    let lefts: Arc<Mutex<BTreeMap<usize, String>>> = Arc::new(Mutex::new(BTreeMap::new()));
    // The run, exactly as `run` does it.
    let summary = match run_phase(
        &plan,
        repo,
        &home,
        &bin,
        &url_a,
        &url_b,
        &file_checks,
        limit_min,
        ahead,
        early,
        &approvals,
        &lefts,
    ) {
        Ok(summary) => summary,
        Err(e) => {
            let text = stop_or(e);
            emit(&OutLine::Final {
                ok: false,
                text: text.clone(),
            });
            return Err(text);
        }
    };
    let stopped = if STOPPED.load(Ordering::SeqCst) {
        Some(STOP_REASON.to_string())
    } else {
        summary.stopped.clone()
    };
    let joined = (0..summary.board.len())
        .all(|t| summary.board.state(t) == crate::State::Joined);
    let ok = stopped.is_none() && joined;
    // The build: only a run that joined every task and stopped nothing, and
    // never for an answer without a plan — that one ended above. The changed
    // files are those between main at the start of the run and main now; the
    // commands come from the "after" list by the same rule as the checks
    // ([`checks_to_run`]). A failed build changes nothing of the result: the
    // work is already joined.
    let mut builds: Vec<String> = Vec::new();
    if ok && !file_after.is_empty() {
        let limit = Duration::from_secs(60 * limit_min);
        let changed = git(repo, &["diff", "--name-only", main_at_start.trim(), "main"])?;
        let changed: Vec<String> = changed
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let after: Vec<Check> = file_after
            .iter()
            .map(|check| Check {
                dir: PathBuf::new(),
                args: vec!["sh".to_string(), "-c".to_string(), check.run.clone()],
                paths: check.paths.clone(),
            })
            .collect();
        // The task the build lines carry: the last task of the plan. A plan
        // is never empty — Plan::parse faults on no tasks — so it cannot
        // underflow here.
        let last_task = plan.tasks.len() - 1;
        for index in checks_to_run(&after, &changed) {
            let command = &file_after[index].run;
            // The build on the wire: the two step lines around the command,
            // started true when it starts and false when it ends, even when
            // the build fails. Like a join, a build is not agent work: the
            // lines go on the wire here, not through the pair loop, and no
            // agent time counts them.
            emit(&OutLine::Step {
                agent: "B",
                task: last_task,
                title: command.clone(),
                step: "build",
                started: true,
                early: false,
            });
            builds.push(run_after_command(repo, &home, command, limit));
            emit(&OutLine::Step {
                agent: "B",
                task: last_task,
                title: command.clone(),
                step: "build",
                started: false,
                early: false,
            });
        }
    }
    // The minutes include the build.
    let minutes = start.elapsed().as_secs_f64() / 60.0;
    let mut text = build_final_text(
        &plan,
        &summary,
        &file_checks,
        &builds,
        minutes,
        &stopped,
        &uncovered,
    );
    // One line at the end per task with a LEFT kept: what it left undone.
    for (id, what) in lefts.lock().unwrap_or_else(|p| p.into_inner()).iter() {
        text.push_str(&format!(
            "\nleft undone in {}: {}",
            plan.tasks[*id].title, what
        ));
    }
    emit(&OutLine::Final {
        ok,
        text: text.clone(),
    });
    if ok {
        Ok(())
    } else {
        Err(text)
    }
}

/// What the planning phase ended with: the plan and the part names the
/// second coverage check still finds missing (empty otherwise), or the
/// answer text when the planner answered `{"answer": TEXT}` instead of a
/// plan.
enum Planned {
    Plan(Plan, Vec<String>),
    Answer(String),
}

/// The planning phase: the prompt of [`crate::plancmd`] through the serve
/// client on the URL of agent B, with the same fault loop (at most 3 tries,
/// the kept candidate accepted when the tries run out) and the same guard
/// against the planner changing the repo. Every frame of the planner goes
/// on the wire as a frame of agent B with no task. The answer goes first
/// through [`crate::direct::cut`], the divided form: Ok(Some(plan)) is the
/// plan, with the goal of the request, and the same checks as a JSON plan;
/// Err(why) is the fault, sent back in the same loop, never an answer
/// without a plan; Ok(None) takes the JSON way of today. A plan of two or
/// more tasks that passes all the present checks goes through the coverage
/// check ([`coverage_check`]) on the URL of agent A, at most twice in one
/// run: a missing part is one fault for the planner, in the same fault
/// loop; the check itself never stops the run.
fn plan_phase(
    repo: &Path,
    bin: &str,
    url_a: &str,
    url_b: &str,
    home: &Path,
    goal: &str,
    approvals: &Arc<Approvals>,
) -> Result<Planned, String> {
    let mut prompt = PROMPT.replace("{goal}", goal);
    prompt = format!("{GO_EXTRA}\n\n{prompt}");
    let mut sends = 0;
    // The replies with no JSON so far in a row: the second one ends the run
    // with its text as the answer.
    let mut no_json = 0;
    // Whether a one-task plan over several files has been sent back once:
    // the next one-task reply is accepted, never sent back twice for this.
    let mut one_task_asked = false;
    // The coverage checks run so far in this run: at most 2.
    let mut coverage = 0;
    let mut kept: Vec<(Plan, Measure)> = Vec::new();
    loop {
        if STOPPED.load(Ordering::SeqCst) {
            return Err(STOP_REASON.to_string());
        }
        let before = status(repo)?;
        let step = ServeStep {
            bin: PathBuf::from(bin),
            cwd: repo.to_path_buf(),
            url: url_b.to_string(),
            sessions_dir: home.join("sessions"),
            limit: Some(PLANNER_LIMIT),
            // The planner works in the original repo: no protected folder.
            protected: None,
            nudge: None,
            stop: None,
        };
        let answer = serve_step(
            &step,
            &prompt,
            &|_, _, frame| emit(&OutLine::Frame {
                agent: "B",
                task: None,
                frame: frame.clone(),
            }),
            &|frame| approvals.answer(Agent::B, frame),
        );
        let answer = match answer {
            Ok(answer) => answer,
            Err(e) => return Err(stop_or(e)),
        };
        if STOPPED.load(Ordering::SeqCst) {
            return Err(STOP_REASON.to_string());
        }
        let after = status(repo)?;
        if after != before {
            return Err(format!(
                "the agent changed the repo: {}",
                changed(&before, &after).join(", ")
            ));
        }
        // Whether the plan came in the divided form, direct or wrapped in
        // the answer object: a plan of the divided form is never sent back
        // for waiting nor for one task over several files; it goes on as it
        // is. The JSON plans keep both rules.
        let mut divided = false;
        let parsed: Result<Plan, String> = match crate::direct::cut(&answer, repo) {
            // The answer in the divided form: the plan, with the goal of
            // the request, and the same checks as a JSON plan.
            Ok(Some(mut plan)) => {
                no_json = 0;
                divided = true;
                plan.goal = goal.to_string();
                Ok(plan)
            }
            // Not the divided form: the JSON way of today, which also
            // carries {"answer": TEXT}.
            Ok(None) => match json_part(&answer) {
                Ok(json_text) => {
                    no_json = 0;
                    // The answer object carries TEXT: when TEXT has a line
                    // that starts with "TASK 1:", it is a plan in the
                    // divided form wrapped in the object, and TEXT goes
                    // through cut as an answer in the divided form;
                    // otherwise go ends with TEXT, and no run.
                    let text = serde_json::from_str::<Value>(&json_text)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("answer")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        });
                    match text {
                        Some(text) if text.lines().any(|line| line.starts_with("TASK 1:")) => {
                            match crate::direct::cut(&text, repo) {
                                Ok(Some(mut plan)) => {
                                    divided = true;
                                    plan.goal = goal.to_string();
                                    Ok(plan)
                                }
                                // The text is not the divided form after
                                // all: the JSON way, Plan::parse.
                                Ok(None) => match Plan::parse(&json_text) {
                                    Ok(plan) => Ok(plan),
                                    Err(faults) => Err(faults.join("\n")),
                                },
                                // The divided form with a fault: the fault
                                // goes back in the same loop.
                                Err(why) => Err(why),
                            }
                        }
                        Some(text) => return Ok(Planned::Answer(text)),
                        None => match Plan::parse(&json_text) {
                            Ok(plan) => Ok(plan),
                            Err(faults) => Err(faults.join("\n")),
                        },
                    }
                }
                Err(why) => {
                    // The reply has no JSON and no TASK line: it is asked
                    // again once, as today. The second reply with none
                    // either ends the run with its text as the answer.
                    no_json += 1;
                    if no_json >= 2 {
                        return Ok(Planned::Answer(answer));
                    }
                    Err(why.to_string())
                }
            },
            // The divided form with a fault: the fault goes back in the
            // same loop, and it never counts as an answer without a plan.
            Err(why) => Err(why),
        };
        let fault: String = match parsed {
            Ok(plan) => {
                let measure = plan.measure();
                // A plan with one task over several files: one agent would
                // write everything while the other waits. Sent back once,
                // kept as it is; the next one-task reply is accepted. A
                // plan of the divided form is never sent back for this.
                if !divided
                    && plan.tasks.len() == 1
                    && plan.tasks[0].files.len() >= 2
                    && !one_task_asked
                {
                    one_task_asked = true;
                    let fault = single_task_fault(&plan);
                    kept.push((plan, measure));
                    fault
                } else if divided
                    || plan.tasks.len() < 2
                    || measure.longest <= 0.0
                    || measure.total / measure.longest >= 1.6
                {
                    // The present checks pass. A plan of the divided form
                    // comes here always: it goes on as it is, never sent
                    // back for waiting. A plan of two or more tasks gets
                    // the coverage check, at most twice in one run.
                    if plan.tasks.len() >= 2 && coverage < 2 {
                        coverage += 1;
                        match coverage_check(repo, bin, url_a, home, goal, &plan, approvals) {
                            Coverage::Fatal(e) => return Err(e),
                            Coverage::Failed(why) => {
                                // The check never stops the run: one warning
                                // on stderr and the plan goes on.
                                eprintln!(
                                    "dsh-pair: the coverage check did not answer, the plan goes on: {why}"
                                );
                                return Ok(Planned::Plan(plan, Vec::new()));
                            }
                            Coverage::Parts(missing) if missing.is_empty() => {
                                return Ok(Planned::Plan(plan, Vec::new()));
                            }
                            Coverage::Parts(missing) if coverage < 2 => {
                                // One fault for the planner, one per part,
                                // in the present fault loop.
                                let fault = missing
                                    .iter()
                                    .map(|m| {
                                        format!(
                                            "no task does this part of the request: {} ({})",
                                            m.part, m.why
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                kept.push((plan, measure));
                                fault
                            }
                            Coverage::Parts(missing) => {
                                // The second check still finds something:
                                // the plan goes on and one warning on
                                // stderr names the parts; the names go with
                                // the plan, for the final text.
                                let names = missing
                                    .iter()
                                    .map(|m| m.part.clone())
                                    .collect::<Vec<_>>();
                                let list = names.join("; ");
                                eprintln!(
                                    "dsh-pair: the coverage check still finds these parts, the plan goes on: {list}"
                                );
                                return Ok(Planned::Plan(plan, names));
                            }
                        }
                    } else {
                        return Ok(Planned::Plan(plan, Vec::new()));
                    }
                } else {
                    let fault = waiting_fault(&plan, &measure);
                    kept.push((plan, measure));
                    fault
                }
            }
            // The fault of the loop, already counted: sent back as it is.
            Err(why) => why,
        };
        if sends >= 3 {
            return match best_kept(&kept) {
                Some((plan, measure)) => {
                    eprintln!(
                        "dsh-pair: the plan leaves one agent waiting, accepted anyway at best {:.2}x",
                        measure.best
                    );
                    Ok(Planned::Plan(plan.clone(), Vec::new()))
                }
                None => Err(fault),
            };
        }
        sends += 1;
        prompt = append_fault(&prompt, &answer, &fault);
    }
}

/// One part of the request that no task of the plan does: its name and why.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct MissingPart {
    pub part: String,
    pub why: String,
}

/// The answer of the coverage check: the JSON `{"missing": [...]}`. Err when
/// the answer has no JSON, no `missing` list, or an entry without a part or
/// a why.
pub fn parse_missing(answer: &str) -> Result<Vec<MissingPart>, String> {
    let json_text = json_part(answer)?;
    let value: Value = serde_json::from_str(&json_text)
        .map_err(|e| format!("the answer is not JSON: {e}"))?;
    let Some(missing) = value.get("missing").and_then(Value::as_array) else {
        return Err("the answer has no missing list".to_string());
    };
    let mut parts = Vec::new();
    for entry in missing {
        let part = entry
            .get("part")
            .and_then(Value::as_str)
            .ok_or("an entry of missing has no part")?;
        let why = entry
            .get("why")
            .and_then(Value::as_str)
            .ok_or("an entry of missing has no why")?;
        parts.push(MissingPart {
            part: part.to_string(),
            why: why.to_string(),
        });
    }
    Ok(parts)
}

/// The {tasks} of the coverage prompt: one line per task with its id, title,
/// request and files.
fn tasks_text(plan: &Plan) -> String {
    plan.tasks
        .iter()
        .enumerate()
        .map(|(id, task)| {
            format!(
                "{id}. {}: {} (files: {})",
                task.title,
                task.request,
                task.files.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What one coverage check ended with.
enum Coverage {
    /// The check ran and answered: the missing parts, empty when every part
    /// of the request has its task.
    Parts(Vec<MissingPart>),
    /// The check could not run (an error, no JSON, the limit): the why.
    Failed(String),
    /// The repo guard or SIGTERM: the run stops, as the planner's does.
    Fatal(String),
}

/// One coverage check: [`COVER_PROMPT`] with the goal and the tasks of the
/// plan, through serve_step on the URL of agent A, in the repo, with the
/// limit of 3 minutes and the same guard against changes in the repo as the
/// planner. Its frames go on the wire as agent A with no task.
fn coverage_check(
    repo: &Path,
    bin: &str,
    url_a: &str,
    home: &Path,
    goal: &str,
    plan: &Plan,
    approvals: &Arc<Approvals>,
) -> Coverage {
    let prompt = COVER_PROMPT
        .replace("{goal}", goal)
        .replace("{tasks}", &tasks_text(plan));
    let before = match status(repo) {
        Ok(before) => before,
        Err(e) => return Coverage::Failed(e),
    };
    let step = ServeStep {
        bin: PathBuf::from(bin),
        cwd: repo.to_path_buf(),
        url: url_a.to_string(),
        sessions_dir: home.join("sessions"),
        limit: Some(COVER_LIMIT),
        // The check reads the repo only: no protected folder, as the planner.
        protected: None,
        nudge: None,
        stop: None,
    };
    let answer = serve_step(
        &step,
        &prompt,
        &|_, _, frame| {
            emit(&OutLine::Frame {
                agent: "A",
                task: None,
                frame: frame.clone(),
            })
        },
        &|frame| approvals.answer(Agent::A, frame),
    );
    if STOPPED.load(Ordering::SeqCst) {
        return Coverage::Fatal(STOP_REASON.to_string());
    }
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => return Coverage::Failed(e),
    };
    let after = match status(repo) {
        Ok(after) => after,
        Err(e) => return Coverage::Failed(e),
    };
    if after != before {
        return Coverage::Fatal(format!(
            "the agent changed the repo: {}",
            changed(&before, &after).join(", ")
        ));
    }
    match parse_missing(&answer) {
        Ok(parts) => Coverage::Parts(parts),
        Err(why) => Coverage::Failed(why),
    }
}

/// The run phase, exactly as [`crate::runcmd`] does it after the plan: the
/// copies reset to origin/main, the identity of the commits, the board, the
/// checks of `.dsh-pair.json`, the ServeWorker and pair::run. The on_event
/// becomes the step lines of the wire.
fn run_phase(
    plan: &Plan,
    repo: &Path,
    home: &Path,
    bin: &str,
    url_a: &str,
    url_b: &str,
    file_checks: &[defaults::FileCheck],
    limit_min: u64,
    ahead: bool,
    early: bool,
    approvals: &Arc<Approvals>,
    lefts: &Arc<Mutex<BTreeMap<usize, String>>>,
) -> Result<Summary, String> {
    // The absolute repo: the prompt rewrite and the protected folder of the
    // serve children match the repo path in its absolute form.
    let repo = std::path::absolute(repo)
        .map_err(|e| format!("cannot make {} absolute: {e}", repo.display()))?;
    let hands = Hands::open(&repo, home)?;
    for agent in [Agent::A, Agent::B] {
        let dir = hands.copy(agent);
        git(&dir, &["fetch", "origin", "main"])?;
        // The copy's main may hold commits the run did not join: save them
        // in refs/rescue before the reset takes them away.
        rescue_unjoined(&dir)?;
        hands.reset(agent, "origin/main")?;
    }
    for name in ["a", "b", "join"] {
        let dir = home.join(name);
        let email = config_get(&dir, "user.email")?;
        if email.map(|e| e.trim().is_empty()).unwrap_or(true) {
            git(&dir, &["config", "user.name", "dsh-pair"])?;
            git(&dir, &["config", "user.email", "dsh-pair@localhost"])?;
        }
    }
    let board = plan
        .board()
        .map_err(|e| format!("the plan does not fit the board: {e:?}"))?;
    let limit = Duration::from_secs(60 * limit_min);
    let checks: Vec<Check> = file_checks
        .iter()
        .map(|check| {
            let mut sandboxed = sandbox_check(home, &check.run, limit);
            // The paths of the check decide when a join runs it.
            sandboxed.paths = check.paths.clone();
            sandboxed
        })
        .collect();
    // The module of every task, for the session of the worker: the tasks
    // that share a file are pieces of one module and go on in one session.
    let modules: Vec<usize> = (0..board.len()).map(|i| board.module(i)).collect();
    // The table of states: the worker and the join events share it.
    let states = Arc::new(Mutex::new(States::default()));
    let worker = ServeWorker {
        plan: plan.clone(),
        bin: PathBuf::from(bin),
        urls: [url_a.to_string(), url_b.to_string()],
        home: home.to_path_buf(),
        sessions: home.join("sessions"),
        limit: Some(limit),
        approvals: Arc::clone(approvals),
        repo: repo.clone(),
        user_home: std::env::var("HOME").unwrap_or_default(),
        modules,
        pieces: Mutex::new(HashMap::new()),
        states: Arc::clone(&states),
        lefts: Arc::clone(lefts),
        ahead,
        early,
        ahead_same: Mutex::new(None),
    };
    let on_event = |event: &Event| {
        emit(&OutLine::Step {
            agent: word(event.agent),
            task: event.id,
            title: event.title.clone(),
            step: event.what.word(),
            started: event.started,
            early: event.early,
        });
        // The tasks a join has just put in main are ready.
        for id in &event.joined {
            states
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .ready(*id);
        }
    };
    crate::pair::run(&hands, board, &worker, &checks, limit, &on_event)
}

/// The commits the copy's main holds that origin/main does not have and does
/// not already carry the same change of (git cherry): each saved in
/// refs/rescue/<short commit> in that copy, and the copy with the saved
/// commits said in one line on stderr. A commit already in main with the
/// same change does not count and is not saved.
fn rescue_unjoined(dir: &Path) -> Result<(), String> {
    let cherry = git(dir, &["cherry", "origin/main", "main"])?;
    let mut saved: Vec<String> = Vec::new();
    for line in cherry.lines() {
        let mut words = line.split_whitespace();
        if words.next() != Some("+") {
            continue;
        }
        let sha = match words.next() {
            Some(sha) => sha,
            None => continue,
        };
        let short = git(dir, &["rev-parse", "--short", sha])?
            .trim()
            .to_string();
        git(dir, &["update-ref", &format!("refs/rescue/{short}"), sha])?;
        saved.push(short);
    }
    if !saved.is_empty() {
        eprintln!("rescue: {}: {}", dir.display(), saved.join(", "));
    }
    Ok(())
}

/// The work-ahead prompt of piece `id`, in the form of its moment, from the
/// one [`AHEAD_PROMPT`] skeleton: `same` when the piece was being written
/// by the other agent when the work ahead started — the card is the other
/// agent's, the pieces that wait for it are listed; false when nobody had
/// started the piece — the card is the agent's own, the text says the other
/// agent receives the work as the beginning of its own, and `writing` — the
/// id of the piece the other agent writes now — is named.
fn ahead_prompt(plan: &Plan, id: usize, same: bool, writing: Option<usize>) -> String {
    let now = writing
        .map(|t| plan.tasks[t].title.clone())
        .unwrap_or_else(|| "none".to_string());
    if same {
        let waiting: Vec<String> = (0..plan.tasks.len())
            .filter(|&t| plan.tasks[t].needs.contains(&id))
            .map(|t| plan.brief(t))
            .collect();
        let waiting = if waiting.is_empty() {
            "none".to_string()
        } else {
            waiting.join("\n\n")
        };
        return AHEAD_PROMPT
            .replace("{OPEN}", OPEN_WRITING)
            .replace("{CARD_HEAD}", "THE CARD OF THE OTHER AGENT (its orders, not yours)")
            .replace("{CARD}", &plan.brief(id))
            .replace("{WAITING}", &format!("PIECES THAT WAIT FOR THAT ONE\n{waiting}\n\n"))
            .replace("{CHOOSE}", CHOOSE_WRITING);
    }
    AHEAD_PROMPT
        .replace("{OPEN}", &OPEN_NEXT.replace("{now}", &now))
        .replace("{CARD_HEAD}", "THE CARD OF THIS PIECE (your orders)")
        .replace("{CARD}", &plan.brief(id))
        .replace("{WAITING}", "")
        .replace("{CHOOSE}", &CHOOSE_NEXT.replace("{now}", &now))
}

/// The opening of the work-ahead prompt when the piece was being written by
/// the other agent: today's text.
const OPEN_WRITING: &str = "Another agent is writing a piece of work right now, alone. You have no piece of your own. Instead of waiting, work out what will be needed next and do it ahead. The other agent does not stop for you. Whatever you have ready is used later, whole or in part, and the rest is thrown away. You can be cut at any moment without warning: only what you have committed counts.";

/// The opening of the work-ahead prompt when nobody had started the piece:
/// the other agent receives what is done as the beginning of its work.
/// `{now}` is the title of the piece the other agent writes now.
const OPEN_NEXT: &str = "Nobody has started this piece. The other agent will receive what you do as the beginning of its work. Do it as if it were yours, in small commits, the most certain part first, with its tests. Another agent is writing {now} right now, alone; you have no piece of your own. Whatever you have ready is used later, whole or in part, and the rest is thrown away. You can be cut at any moment without warning: only what you have committed counts.";

/// The HOW TO CHOOSE bullets of the work-ahead prompt when the piece was
/// being written by the other agent: today's text.
const CHOOSE_WRITING: &str = "HOW TO CHOOSE\n- Look at git log and at the draft first: what is done, what the other agent does now, what is left.\n- When a piece waits for that one, start on that piece, with the names and signatures that the card promises.\n- When none waits, do a part of the other agent's piece that it will reach late and that would cost it many steps: first its tests, then the facts that it will have to search for.\n- Do not do what it is doing now: it will finish that before you.\n";

/// The HOW TO CHOOSE bullets of the work-ahead prompt when nobody had
/// started the piece: the piece is the agent's own to do, and a line that
/// the other agent may be in the same files — which is expected, because
/// each works in its own copy — so change every file this piece needs,
/// leave the part of {now} as it is, and use the names and signatures its
/// card gives. `{now}` names the piece the other agent writes now.
const CHOOSE_NEXT: &str = "HOW TO CHOOSE\n- Look at git log and at the draft first: what is done, what the other agent does now, what is left.\n- The other agent is writing {now} right now, and it may be in the same files as this piece. That is expected: you work in your own copy, so change every file that this piece needs. Leave the part that belongs to {now} as it is, and use the names and signatures that it will leave, as your card gives them.\n";

pub fn build_final_text(
    plan: &crate::plan::Plan,
    summary: &crate::pair::Summary,
    checks: &[defaults::FileCheck],
    builds: &[String],
    minutes: f64,
    stopped: &Option<String>,
    missing: &[String],
) -> String {
    let done: Vec<usize> = (0..summary.board.len())
        .filter(|&t| summary.board.state(t) == crate::State::Joined)
        .collect();
    let tasks = if done.is_empty() {
        "tasks done: none".to_string()
    } else {
        let list: Vec<String> = done
            .iter()
            .map(|&id| {
                let task = &plan.tasks[id];
                if task.files.is_empty() {
                    task.title.clone()
                } else {
                    format!("{} ({})", task.title, task.files.join(", "))
                }
            })
            .collect();
        format!("tasks done: {}", list.join("; "))
    };
    // The verdict of each check comes from the run, not from the stop: the
    // state of its last run in a join — passed or failed — and one that
    // never ran in any join is not needed. A check that passed at the end
    // after failing before says "passed (failed N times before)".
    let checks = if checks.is_empty() {
        "checks: none".to_string()
    } else {
        let list: Vec<String> = checks
            .iter()
            .zip(summary.checks.iter())
            .map(|(check, end)| {
                let word = match end {
                    crate::pair::CheckEnd::Passed => "passed".to_string(),
                    crate::pair::CheckEnd::Failed => "failed".to_string(),
                    crate::pair::CheckEnd::NotNeeded => "not needed".to_string(),
                    crate::pair::CheckEnd::PassedAfterFail(before) => format!(
                        "passed (failed {} time{} before)",
                        before,
                        if *before == 1 { "" } else { "s" }
                    ),
                };
                format!("{} — {word}", check.run)
            })
            .collect();
        format!("checks: {}", list.join("; "))
    };
    let faults = format!(
        "faults found and fixed: {} reviews, {} fixes",
        summary.reviews, summary.fixes
    );
    let minutes = format!("minutes: {minutes:.1}");
    // The work line: one entry per agent that has a time, A then B, joined
    // with "; ". Omitted whole when neither agent has a time.
    let work = {
        let mut entries: Vec<String> = Vec::new();
        for (letter, time) in [("A", summary.times[0]), ("B", summary.times[1])] {
            if let Some(time) = time {
                entries.push(format!(
                    "{letter} {:.1} min, waited {:.1}",
                    time.work, time.waited
                ));
            }
        }
        if entries.is_empty() {
            None
        } else {
            Some(format!("work: {}", entries.join("; ")))
        }
    };
    let why = match stopped {
        Some(why) => format!("stopped: {why}"),
        None => "ran to its end".to_string(),
    };
    // One line per piece, after the work line, the longest first:
    // "- 15m 27s A: <title>", and "- not started: <title>" for a task
    // that never started. The time of a piece is the sum of its write,
    // review and fix steps; a join and a build never count, and its agent
    // is the one that writes it.
    let mut piece_lines: Vec<(f64, String)> = summary
        .pieces
        .iter()
        .enumerate()
        .map(|(id, piece)| match piece {
            Some(piece) => (
                piece.seconds,
                format!(
                    "- {} {}: {}",
                    piece_time_text(piece.seconds),
                    word(piece.agent),
                    plan.tasks[id].title
                ),
            ),
            None => (
                f64::NEG_INFINITY,
                format!("- not started: {}", plan.tasks[id].title),
            ),
        })
        .collect();
    piece_lines.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // The pieces that end Stuck: one line right after the tasks line, one
    // entry per piece — the title and the files of the plan's task — the
    // entries joined with "; ". No line when no piece ends Stuck.
    let set_aside = if summary.set_aside.is_empty() {
        None
    } else {
        let list: Vec<String> = summary
            .set_aside
            .iter()
            .map(|(id, title)| {
                let files = &plan.tasks[*id].files;
                if files.is_empty() {
                    title.clone()
                } else {
                    format!("{title}: {}", files.join(", "))
                }
            })
            .collect();
        Some(format!("set aside: {}", list.join("; ")))
    };
    // One line per piece that ended with nothing to change, right after the
    // tasks line, in board order: the title of the plan's task, and the
    // answer when the record carries one.
    let no_change_lines: Vec<String> = summary
        .no_change
        .iter()
        .map(|(id, answer)| match answer {
            Some(answer) => format!(
                "no change: {}; it said: {answer}",
                plan.tasks[*id].title
            ),
            None => format!("no change: {}", plan.tasks[*id].title),
        })
        .collect();
    // One line per "after" command, after the checks line: built or failed,
    // as the run reported it.
    let mut parts: Vec<String> = vec![tasks];
    parts.extend(no_change_lines);
    if let Some(set_aside) = set_aside {
        parts.push(set_aside);
    }
    parts.push(checks);
    parts.extend(builds.iter().cloned());
    parts.push(faults);
    parts.push(minutes);
    if let Some(work) = work {
        parts.push(work);
    }
    parts.extend(piece_lines.into_iter().map(|(_, line)| line));
    // One line per record of the early writes, after the lines of the
    // pieces: the agent, the title of the piece, the seconds of its write
    // and of its wait for the pieces below it, and how it landed — clean,
    // settled or written again. No line when the list is empty.
    let early_lines: Vec<String> = summary
        .early
        .iter()
        .map(|rec| {
            let land = match rec.land {
                crate::pair::Land::Clean => "landed clean".to_string(),
                crate::pair::Land::Settled => "settled".to_string(),
                crate::pair::Land::Retried => "written again".to_string(),
            };
            format!(
                "- {} began early: {}, wrote {}, waited {} for the pieces below it, {}",
                word(rec.agent),
                plan.tasks[rec.id].title,
                piece_time_text(rec.write_seconds),
                piece_time_text(rec.wait_seconds),
                land
            )
        })
        .collect();
    parts.extend(early_lines);
    // One line per record of the work ahead, after the lines of the
    // pieces: the agent, the title of the piece, the time, how it ended —
    // ready, cut, nothing, failed with its reason — the subjects of the
    // commits Kept saved, and what the writer of the piece did with it:
    // used all, part, nothing or not said; "not delivered" when the work
    // ahead was on a piece that was being written at the same time;
    // "nothing kept" when the work ahead kept nothing. No line when the
    // list is empty.
    let ahead_lines: Vec<String> = summary
        .ahead
        .iter()
        .map(|rec| {
            let end = match &rec.end {
                crate::pair::AheadEnd::Ready(_) => "ready".to_string(),
                crate::pair::AheadEnd::Cut(_) => "cut".to_string(),
                crate::pair::AheadEnd::Nothing => "nothing".to_string(),
                crate::pair::AheadEnd::Failed(why) => format!("failed: {why}"),
            };
            let mut line = format!(
                "- {}: {}, {}, {}",
                word(rec.agent),
                plan.tasks[rec.id].title,
                piece_time_text(rec.seconds),
                end
            );
            if let Some(kept) = &rec.kept
                && !kept.subjects.is_empty()
            {
                line.push_str(&format!(", commits: {}", kept.subjects.join(", ")));
            }
            let used = if rec.same {
                "not delivered".to_string()
            } else if rec.kept.is_none() {
                // The work ahead kept nothing: there is nothing it could be
                // used for, so the line says so instead of "used: not said".
                "nothing kept".to_string()
            } else {
                match summary
                    .ahead_used
                    .iter()
                    .find(|(t, _)| *t == rec.id)
                {
                    Some((_, word)) => format!("used: {word}"),
                    None => "used: not said".to_string(),
                }
            };
            line.push_str(&format!(", {used}"));
            line
        })
        .collect();
    parts.extend(ahead_lines);
    parts.push(why);
    let mut text = parts.join("\n");
    // When the second coverage check still finds missing parts, the final
    // text names them on one more line at the end.
    if !missing.is_empty() {
        text.push_str(&format!(
            "\nnot covered by the plan: {}",
            missing.join("; ")
        ));
    }
    text
}

/// The text a piece left undone: the lines of the answer that start with
/// "LEFT:", trimmed and joined with "; ". None when there is none to keep:
/// a line with no text, or whose first word is "nothing" or "none" — in
/// any case, with or without a final dot — is not kept.
fn left_undone(answer: &str) -> Option<String> {
    let kept: Vec<String> = answer
        .lines()
        .filter_map(|line| line.strip_prefix("LEFT:").map(str::trim))
        .filter(|text| !text.is_empty())
        .filter(|text| {
            let first = text
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches('.')
                .to_lowercase();
            first != "nothing" && first != "none"
        })
        .map(String::from)
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

/// How long a piece took, the dock's way: seconds under a minute ("48s"),
/// minutes and seconds from one ("2m 36s").
fn piece_time_text(seconds: f64) -> String {
    let secs = seconds as u64;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// Runs one "after" command in the original repo with `sh -c`, in a process
/// group of its own so SIGTERM stops it as the other children, with the time
/// limit of the checks; its output goes to `<home>/build.log`, never to the
/// wire. The line for the final text: `built: <command> (<seconds> s)` or
/// `build failed: <command>: <last line of its output>`. A failed build
/// changes nothing of the run: the line says it and nothing more.
fn run_after_command(repo: &Path, home: &Path, command: &str, limit: Duration) -> String {
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::process::CommandExt;
    let log = home.join("build.log");
    let from = std::fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&log) else {
        return format!("build failed: {command}: cannot open {}", log.display());
    };
    let Ok(out) = file.try_clone() else {
        return format!("build failed: {command}: cannot clone the log file");
    };
    let Ok(err) = file.try_clone() else {
        return format!("build failed: {command}: cannot clone the log file");
    };
    let start = Instant::now();
    let child = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(repo)
        .env_clear()
        .envs(dsh_exec::target_env(std::env::vars()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(out))
        .stderr(std::process::Stdio::from(err))
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return format!("build failed: {command}: cannot run sh: {e}"),
    };
    let pid = child.id();
    let done = Arc::new(AtomicBool::new(false));
    let watcher_done = done.clone();
    let killer = thread::spawn(move || {
        let start = Instant::now();
        loop {
            if watcher_done.load(Ordering::Acquire) {
                return;
            }
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(Duration::from_millis(10)));
        }
        if !watcher_done.load(Ordering::Acquire) {
            // The build passed its limit: kill its whole process group.
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .status();
        }
    });
    let status = child.wait();
    done.store(true, Ordering::Release);
    let _ = killer.join();
    let seconds = start.elapsed().as_secs();
    let passed = matches!(&status, Ok(status) if status.success());
    if passed {
        return format!("built: {command} ({seconds} s)");
    }
    // The last line of its output, from what this command wrote.
    let mut buf = Vec::new();
    if let Ok(mut file) = std::fs::File::open(&log)
        && file.seek(SeekFrom::Start(from)).is_ok()
    {
        let _ = file.read_to_end(&mut buf);
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let last = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("no output");
    format!("build failed: {command}: {last}")
}

pub fn go_home(
    home_env: Option<String>,
    exe: &std::path::Path,
    repo: &std::path::Path,
    explicit: Option<std::path::PathBuf>,
) -> Result<std::path::PathBuf, String> {
    if let Some(home) = explicit {
        return Ok(home);
    }
    // exe is the running program: go names no home beside the repo, so it
    // stays out of the naming; it is carried for the callers' signature.
    let _ = exe;
    defaults::default_go_home(home_env, repo)
}

/// The lock of a home: created with create-new before planning; a second go
/// in the same home refuses with an Err and no wire. Removed on drop.
struct Lock(PathBuf);

impl Lock {
    fn take(home: &Path) -> Result<Lock, String> {
        let path = home.join("go.lock");
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => Ok(Lock(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
                "another dsh-pair go is running in {}: the home is taken",
                home.display()
            )),
            Err(e) => Err(format!("cannot take {}: {e}", path.display())),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The incoming approvals of the wire, per agent: (id, outcome) pairs in
/// arrival order, and whether stdin ended. An ask waits for the pair side;
/// with stdin ended it fails closed.
#[derive(Default)]
struct Approvals {
    state: Mutex<ApproveState>,
    wakes: [Condvar; 2],
}

#[derive(Default)]
struct ApproveState {
    queue: [VecDeque<(Value, String)>; 2],
    closed: [bool; 2],
}

impl Approvals {
    /// Queues one approval line for the agent, and wakes its ask.
    fn push(&self, agent: Agent, id: Value, outcome: String) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.queue[agent.index()].push_back((id, outcome));
        drop(state);
        self.wakes[agent.index()].notify_one();
    }

    /// Queues nothing: stdin ended, every waiting ask fails closed.
    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.closed[0] = true;
        state.closed[1] = true;
        drop(state);
        self.wakes[0].notify_all();
        self.wakes[1].notify_all();
    }

    /// The JSON-RPC result of one ask: the outcome the pair side sent for
    /// the id of the frame, or the oldest outcome when the ids do not match,
    /// or a rejection when stdin ended with the ask pending.
    fn answer(&self, agent: Agent, frame: &Value) -> Value {
        let id = frame.get("id").cloned().unwrap_or(Value::Null);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            let queue = &mut state.queue[agent.index()];
            let pos = queue
                .iter()
                .position(|(qid, _)| *qid == id)
                .or_else(|| (!queue.is_empty()).then_some(0));
            if let Some(pos) = pos
                && let Some((_, outcome)) = queue.remove(pos)
            {
                return json!({"outcome": outcome});
            }
            if state.closed[agent.index()] {
                return json!({"outcome": "rejected"});
            }
            state = self.wakes[agent.index()].wait(state).unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// The stdin thread: one JSON line per approval, answered to the agent it
/// names; every other line is one warning on stderr and the thread goes on.
fn stdin_reader(approvals: Arc<Approvals>) {
    let mut lines = std::io::stdin().lock().lines();
    while let Some(Ok(line)) = lines.next() {
        let text = line.trim().to_string();
        if text.is_empty() {
            continue;
        }
        match parse_in_line(&text) {
            Ok(InLine::Approval { agent, id, outcome }) => match agent.as_str() {
                "A" => approvals.push(Agent::A, id, outcome),
                "B" => approvals.push(Agent::B, id, outcome),
                other => eprintln!(
                    "dsh-pair: an approval names the agent {other}: only A and B answer"
                ),
            },
            Err(e) => eprintln!("dsh-pair: {e}"),
        }
    }
    approvals.close();
}

/// A new session id: "session-" plus a uuid v4 — 16 bytes from
/// /dev/urandom with the version nibble 4 and the variant nibble 8, 9, a or
/// b — written as 8-4-4-4-12 lowercase hex. It is the only form the session
/// log keeps; any other id is replaced by a new one.
fn new_session_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .map_err(|e| format!("cannot read /dev/urandom: {e}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "session-{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// The worker of a pair over the serve client: one serve child per step,
/// the prompts of [`crate::worker`], the sessions of the home under
/// `<home>/sessions` so they never show in the user's list, every frame of
/// the child on the wire, and every ask of the child answered from the wire.
struct ServeWorker {
    plan: Plan,
    bin: PathBuf,
    urls: [String; 2],
    home: PathBuf,
    sessions: PathBuf,
    limit: Option<Duration>,
    approvals: Arc<Approvals>,
    /// The original repo, absolute: every prompt of a copy step goes
    /// through [`prompt_in_copy`] with it, and the serve child carries it
    /// as the protected folder.
    repo: PathBuf,
    /// $HOME, for the `~/...` and `$HOME/...` forms of the repo path.
    user_home: String,
    /// The module of every task, from [`crate::Board::module`]: the tasks
    /// that share a file are pieces of one module.
    modules: Vec<usize>,
    /// Per (agent, module): the session id of the module and the commit its
    /// copy had when its last write or fix ended. The first piece of a
    /// module opens the session, the next pieces and the fixes resume it.
    pieces: Mutex<HashMap<(usize, usize), (String, String)>>,
    /// The table of states the two agents share: what each took and
    /// changed, and what is ready.
    states: Arc<Mutex<States>>,
    /// What the pieces left undone, by task id: the text of the LEFT lines
    /// of the Ok answers of the writes and fixes.
    lefts: Arc<Mutex<BTreeMap<usize, String>>>,
    /// The "ahead" switch of `.dsh-pair.json`: when on, a free agent works
    /// ahead ([`Worker::works_ahead`]).
    ahead: bool,
    /// The "early" switch of `.dsh-pair.json`: when on with "ahead", a free
    /// agent begins the next piece on top of the unfinished work of the
    /// other ([`Worker::writes_early`]).
    early: bool,
    /// The piece of the work ahead that runs now — its id and whether the
    /// piece was being written when the work ahead started — recorded by
    /// [`ServeWorker::ahead`] and read by [`ServeWorker::write`]: the
    /// write of a worked-ahead piece carries the DONE AHEAD block.
    ahead_same: Mutex<Option<(usize, bool)>>,
}

impl ServeWorker {
    /// One step of the worker: the serve child of the agent's URL in the
    /// copy, the prompt as the task under the given session, the frames on
    /// the wire, the asks from the wire. The `alarm` is the alarm of a
    /// piece (a write or a fix): when the step runs too long, one steer
    /// tells the agent to finish; a review carries none. A step refused at
    /// once when SIGTERM stopped the run.
    fn step(
        &self,
        agent: Agent,
        copy: &Path,
        task_id: usize,
        prompt: &str,
        session: &SessionUse,
        alarm: bool,
    ) -> Result<String, String> {
        if STOPPED.load(Ordering::SeqCst) {
            return Err(STOP_REASON.to_string());
        }
        // The prompt of a copy step: the repo path in its three forms
        // becomes the agent's copy, and one line names the copy.
        let prompt = prompt_in_copy(prompt, &self.repo, copy, &self.user_home);
        let step = ServeStep {
            bin: self.bin.clone(),
            cwd: copy.to_path_buf(),
            url: self.urls[agent.index()].clone(),
            sessions_dir: self.sessions.clone(),
            limit: self.limit,
            // The serve child must never write in the original repo.
            protected: Some(self.repo.clone()),
            // The alarm of a piece: a write or a fix that runs too long is
            // told to finish; a review carries none.
            nudge: alarm.then(|| Nudge {
                after: NUDGE_AFTER,
                tokens: NUDGE_TOKENS,
                text: NUDGE_TEXT.to_string(),
            }),
            // The pair never cuts a piece step.
            stop: None,
        };
        let word = word(agent);
        serve_step_in(
            &step,
            session,
            &prompt,
            &|_, _, frame| {
                emit(&OutLine::Frame {
                    agent: word,
                    task: Some(task_id),
                    frame: frame.clone(),
                })
            },
            &|frame| self.approvals.answer(agent, frame),
        )
    }

    /// The head of the copy, "" when it cannot be read.
    fn head(&self, copy: &Path) -> String {
        git(copy, &["rev-parse", "HEAD"])
            .map(|out| out.trim().to_string())
            .unwrap_or_default()
    }

    /// The files that differ between `commit` and the copy now, empty when
    /// they cannot be told apart.
    fn changed_files(&self, copy: &Path, commit: &str) -> Vec<String> {
        git(copy, &["diff", "--name-only", commit, "HEAD"])
            .map(|out| {
                out.lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Keeps the session and the head of the copy for the (agent, module):
    /// the next piece of the module resumes it from there.
    fn record(&self, agent: Agent, module: usize, copy: &Path, session: &str) {
        let head = self.head(copy);
        let mut pieces = self.pieces.lock().unwrap_or_else(|p| p.into_inner());
        pieces.insert((agent.index(), module), (session.to_string(), head));
    }

    /// The table of states for a moment: `f` runs with the table, and the
    /// lock is held only while `f` runs, never across a step or a git
    /// command.
    fn with_states<R>(&self, f: impl FnOnce(&mut States) -> R) -> R {
        f(&mut self.states.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// The prompt with the [`States::block`] of `agent` before it, one empty
    /// line between them; the prompt as it is when the block is empty.
    fn prompt_with_block(&self, agent: Agent, prompt: String) -> String {
        let block = self.with_states(|states| states.block(agent));
        if block.is_empty() {
            prompt
        } else {
            format!("{block}\n\n{prompt}")
        }
    }

    /// The prompt with the [`States::block_early`] of `agent` before it —
    /// the block without the TAKEN lines, an early write needs those files
    /// — one empty line between them; the prompt as it is when the block
    /// is empty.
    fn prompt_with_block_early(&self, agent: Agent, prompt: String) -> String {
        let block = self.with_states(|states| states.block_early(agent));
        if block.is_empty() {
            prompt
        } else {
            format!("{block}\n\n{prompt}")
        }
    }

    /// Keeps the LEFT lines of an Ok answer of a write or a fix with the
    /// id of the task; a later answer of the same task takes the place of
    /// the earlier one, and an answer with nothing to keep changes nothing.
    fn record_left(&self, task: usize, answer: &str) {
        if let Some(text) = left_undone(answer) {
            self.lefts
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(task, text);
        }
    }

    /// After an Ok answer: the changes since `head` go to the table of
    /// states, each with the files that use its name. The git commands run
    /// with no lock held.
    fn record_changes(&self, agent: Agent, task: &crate::Task, copy: &Path, head: &str) {
        for change in kit::changes_since(copy, head) {
            let used_in = kit::used_in(copy, &change.name);
            self.with_states(|states| {
                states.change(agent, task.id, &change.name, &change.shape, &used_in)
            });
        }
    }

    /// A piece of a module — a write or a fix: the first piece opens a new
    /// session, the next pieces and the fixes resume it, with the block of
    /// [`resume_block`] and the files that changed since its last piece
    /// before the prompt. When the resume fails, the piece runs again in a
    /// new session with the normal prompt, and one line on stderr says so;
    /// the run goes on.
    fn piece(&self, agent: Agent, copy: &Path, task: &crate::Task, prompt: &str) -> Result<String, String> {
        let module = self.modules[task.id];
        let known = {
            let pieces = self.pieces.lock().unwrap_or_else(|p| p.into_inner());
            pieces.get(&(agent.index(), module)).cloned()
        };
        let Some((session, commit)) = known else {
            let id = new_session_id()?;
            let answer = self.step(agent, copy, task.id, prompt, &SessionUse::New(id.clone()), true)?;
            self.record(agent, module, copy, &id);
            return Ok(answer);
        };
        let changed = self.changed_files(copy, &commit);
        let resumed = format!("{}\n\n{}", resume_block(&changed), prompt);
        match self.step(
            agent,
            copy,
            task.id,
            &resumed,
            &SessionUse::Resume(session.clone()),
            true,
        ) {
            Ok(answer) => {
                self.record(agent, module, copy, &session);
                Ok(answer)
            }
            Err(why) if why.starts_with("resume: ") => {
                eprintln!(
                    "dsh-pair: the resume of {} in module {module} failed, the piece goes on in a new session: {why}",
                    word(agent)
                );
                let id = new_session_id()?;
                let answer = self.step(agent, copy, task.id, prompt, &SessionUse::New(id.clone()), true)?;
                self.record(agent, module, copy, &id);
                Ok(answer)
            }
            Err(why) => Err(why),
        }
    }
}

impl Worker for ServeWorker {
    fn write(
        &self,
        agent: Agent,
        copy: &Path,
        task: &crate::Task,
        ahead: Option<&Kept>,
    ) -> Result<String, String> {
        // Before the step: the task is taken with its files, and the head
        // of the copy is kept for the changes since it.
        self.with_states(|states| states.take(agent, task.id, &task.files));
        let head = self.head(copy);
        let prompt = self.prompt_with_block(agent, write_prompt(&self.plan.brief(task.id)));
        // The piece had a work ahead on it: the kept commits go in a block
        // before the card, with their real start, tip and subjects. The
        // commits are already fetched into the copy; nothing is applied.
        let prompt = match ahead {
            Some(kept) => format!("{}\n\n{}", done_ahead(kept), prompt),
            None => prompt,
        };
        match self.piece(agent, copy, task, &prompt) {
            Ok(answer) => {
                self.record_changes(agent, task, copy, &head);
                self.record_left(task.id, &answer);
                Ok(answer)
            }
            Err(why) => {
                // The task is dropped off the table.
                self.with_states(|states| states.release(task.id));
                Err(why)
            }
        }
    }

    /// The early write: as [`ServeWorker::write`], with two differences —
    /// the block of states goes without the TAKEN lines, this piece needs
    /// those files, and the [`early_block`] of the pieces the piece is
    /// built on goes before the card.
    fn write_early(
        &self,
        agent: Agent,
        copy: &Path,
        task: &crate::Task,
        base: &[usize],
    ) -> Result<String, String> {
        // Before the step: the task is taken with its files, and the head
        // of the copy is kept for the changes since it.
        self.with_states(|states| states.take(agent, task.id, &task.files));
        let head = self.head(copy);
        let titles: Vec<String> = base
            .iter()
            .map(|&id| self.plan.tasks[id].title.clone())
            .collect();
        let prompt = self.prompt_with_block_early(
            agent,
            format!(
                "{}\n\n{}",
                early_block(&titles),
                write_prompt(&self.plan.brief(task.id))
            ),
        );
        match self.piece(agent, copy, task, &prompt) {
            Ok(answer) => {
                self.record_changes(agent, task, copy, &head);
                self.record_left(task.id, &answer);
                Ok(answer)
            }
            Err(why) => {
                // The task is dropped off the table.
                self.with_states(|states| states.release(task.id));
                Err(why)
            }
        }
    }

    fn review(
        &self,
        agent: Agent,
        copy: &Path,
        task: &crate::Task,
        diff: &str,
    ) -> Result<Option<String>, String> {
        let path = self.home.join(format!("review-{}.diff", task.id));
        std::fs::write(&path, diff).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        let prompt = review_prompt(&self.plan.brief(task.id), &path.display().to_string());
        // A review always opens a session of its own.
        let id = new_session_id()?;
        let answer = self.step(agent, copy, task.id, &prompt, &SessionUse::New(id), false)?;
        match review_verdict(&answer) {
            Ok(verdict) => Ok(verdict),
            Err(why) => {
                // The answer is not a verdict: it and what is wrong with it
                // are given back, and the agent is asked only to rewrite it
                // in the right form; a second bad answer is the Err that
                // drops the task. The rewrite is a session of its own too.
                let again = review_rewrite_prompt(&answer, &why);
                let id = new_session_id()?;
                let answer = self.step(agent, copy, task.id, &again, &SessionUse::New(id), false)?;
                review_verdict(&answer)
            }
        }
    }

    fn fix(&self, agent: Agent, copy: &Path, task: &crate::Task, report: &str) -> Result<String, String> {
        // Before the step: the head of the copy is kept for the changes
        // since it. A fix does not take the task; the write already did.
        let head = self.head(copy);
        let prompt = self.prompt_with_block(agent, fix_prompt(&self.plan.brief(task.id), report));
        match self.piece(agent, copy, task, &prompt) {
            Ok(answer) => {
                self.record_changes(agent, task, copy, &head);
                self.record_left(task.id, &answer);
                Ok(answer)
            }
            Err(why) => Err(why),
        }
    }

    fn works_ahead(&self) -> bool {
        self.ahead
    }

    /// The early write is on only when both switches are on: the free agent
    /// works ahead and begins the next piece on top of the unfinished work.
    fn writes_early(&self) -> bool {
        self.ahead && self.early
    }

    /// One serve step in the agent's copy, in a new session, with the same
    /// limit, the same protected folder and the same prompt rewrite as a
    /// piece, no nudge, and the stop flag: the step is cut as soon as `stop`
    /// is set. The states table, the LEFT lines and the sessions of the
    /// pieces are left alone. The approval requests of the child are
    /// answered "rejected" at once — never asked on the wire, whose answer
    /// would wait in the queue for the next real request — and the ask goes
    /// out on no frame; every other frame goes out like the frames of a
    /// piece, with the id of the piece the other agent writes. Two step
    /// lines with the word "ahead" go out around the frames — started
    /// before, not started after, also when the step is cut or fails.
    fn ahead(
        &self,
        agent: Agent,
        copy: &Path,
        task: &crate::Task,
        stop: &Arc<AtomicBool>,
    ) -> Result<Option<String>, String> {
        // The form of the prompt: the piece the other agent is writing now,
        // when it is being written — the same moment as the work ahead —
        // and none otherwise. The record lets the write of the piece know
        // which form ran on it.
        let writing = self.with_states(|states| states.writing_task(agent));
        let same = writing == Some(task.id);
        *self.ahead_same.lock().unwrap_or_else(|p| p.into_inner()) = Some((task.id, same));
        let prompt = prompt_in_copy(
            &ahead_prompt(&self.plan, task.id, same, writing),
            &self.repo,
            copy,
            &self.user_home,
        );
        let id = new_session_id()?;
        let step = ServeStep {
            bin: self.bin.clone(),
            cwd: copy.to_path_buf(),
            url: self.urls[agent.index()].clone(),
            sessions_dir: self.sessions.clone(),
            limit: self.limit,
            // The serve child must never write in the original repo.
            protected: Some(self.repo.clone()),
            // The work ahead carries no nudge.
            nudge: None,
            // The cut: the step ends its child as soon as the wait ends.
            stop: Some(Arc::clone(stop)),
        };
        let word = word(agent);
        // The work ahead is a step on the wire like the others, with the
        // word "ahead": the agent is the free one, the id and the title
        // those of the piece the other agent writes. It goes out here and
        // not through pair::Event, so the times of the agents and of the
        // pieces never count it. The end line goes out whatever the step
        // does — done, cut or failed.
        emit(&OutLine::Step {
            agent: word,
            task: task.id,
            title: task.title.clone(),
            step: "ahead",
            started: true,
            early: false,
        });
        let result = serve_step_in(
            &step,
            &SessionUse::New(id),
            &prompt,
            &|_, _, frame| {
                // The approval request never goes to the window: it is
                // answered rejected at once, below.
                if frame.get("method").and_then(Value::as_str) == Some("approval/request") {
                    return;
                }
                emit(&OutLine::Frame {
                    agent: word,
                    task: Some(task.id),
                    frame: frame.clone(),
                });
            },
            &|_| json!({"outcome": "rejected"}),
        );
        emit(&OutLine::Step {
            agent: word,
            task: task.id,
            title: task.title.clone(),
            step: "ahead",
            started: false,
            early: false,
        });
        *self.ahead_same.lock().unwrap_or_else(|p| p.into_inner()) = None;
        match result {
            Ok(answer) => Ok(Some(answer)),
            // The cut while the stop flag is up: nothing, not an Err.
            Err(why) if why.starts_with("cut: ") && stop.load(Ordering::SeqCst) => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// The settle of an early write: the session of the piece — the one
    /// [`ServeWorker::piece`] recorded — goes on with the [`settle_prompt`];
    /// when it cannot be resumed, a new one runs it, as `piece` does. An Ok
    /// answer updates the changes and the LEFT lines, as [`ServeWorker::write`]
    /// does.
    fn settle(
        &self,
        agent: Agent,
        copy: &Path,
        task: &crate::Task,
        kept: &Kept,
        conflict: &[String],
    ) -> Result<String, String> {
        let head = self.head(copy);
        let prompt = settle_prompt(
            &write_prompt(&self.plan.brief(task.id)),
            kept,
            conflict,
        );
        let module = self.modules[task.id];
        let known = {
            let pieces = self.pieces.lock().unwrap_or_else(|p| p.into_inner());
            pieces.get(&(agent.index(), module)).cloned()
        };
        let answer = match known {
            Some((session, _)) => {
                match self.step(
                    agent,
                    copy,
                    task.id,
                    &prompt,
                    &SessionUse::Resume(session.clone()),
                    true,
                ) {
                    Ok(answer) => {
                        self.record(agent, module, copy, &session);
                        Ok(answer)
                    }
                    Err(why) if why.starts_with("resume: ") => {
                        eprintln!(
                            "dsh-pair: the resume of {} in module {module} failed, the settle goes on in a new session: {why}",
                            word(agent)
                        );
                        let id = new_session_id()?;
                        let answer = self.step(agent, copy, task.id, &prompt, &SessionUse::New(id.clone()), true)?;
                        self.record(agent, module, copy, &id);
                        Ok(answer)
                    }
                    Err(why) => Err(why),
                }
            }
            None => {
                let id = new_session_id()?;
                let answer = self.step(agent, copy, task.id, &prompt, &SessionUse::New(id.clone()), true)?;
                self.record(agent, module, copy, &id);
                Ok(answer)
            }
        }?;
        self.record_changes(agent, task, copy, &head);
        self.record_left(task.id, &answer);
        Ok(answer)
    }
}

/// The DONE AHEAD block of a write whose piece the other agent worked ahead
/// on: the kept commits, with their real start, tip and subjects, before
/// the card.
fn done_ahead(kept: &Kept) -> String {
    format!(
        "DONE AHEAD\nWhile it waited, the other agent began this piece, from an unfinished copy of your code. It is a draft: nobody has checked it. Its commits are {}..{}:\n{}\nLook at it first: git diff {} {}. When it follows your card, take it with git cherry-pick {}..{}, check it against the card line by line, correct it, and run its tests. Take only a part when only a part is right, and nothing when it is wrong: your card decides, not the draft. End your answer with one line: AHEAD: all, AHEAD: part, or AHEAD: nothing, and a few words why.",
        kept.start,
        kept.tip,
        kept.subjects.join("\n"),
        kept.start,
        kept.tip,
        kept.start,
        kept.tip
    )
}

/// The block before the card of an early write: the pieces the piece is
/// built on, one "- title" line each, and what the agent does with the
/// unfinished copy. Pure.
fn early_block(titles: &[String]) -> String {
    let list = titles
        .iter()
        .map(|title| format!("- {title}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "YOU BEGIN EARLY\nThe other agent has not finished these pieces yet, and your piece is built on top of them:\n{list}\nYour copy holds what it had a moment ago. If the last commit is \"the draft of the other agent\", that is unfinished work: it may not compile yet. It is not yours: do not finish it, correct it or commit it again.\n- Do your whole piece as your card says. You may change the files that your card names, also when the other agent is in them: each works in its own copy.\n- Touch only the lines that your piece needs, and keep your change apart from the code of those pieces. The program will put your commits on top of their final version.\n- For what those pieces will leave, use the names and signatures that your card gives.\n- If something does not compile because of the unfinished part, write your code and its tests anyway, commit, and say in the commit message what you could not run.\n- Small commits. Do not rebase, do not change branch main."
    )
}

/// The prompt of a settle: the finished pieces below the piece, with their
/// commits, the conflict — or the piece set aside when there is none — and
/// the card of the piece. Pure.
fn settle_prompt(card: &str, kept: &Kept, conflict: &[String]) -> String {
    let conflict = if conflict.is_empty() {
        "A piece that yours was built on was set aside: its code is not here. Do your piece without it where you can, and say what is missing.".to_string()
    } else {
        format!("They conflict in: {}", conflict.join(", "))
    };
    format!(
        "THE PIECES BELOW YOURS ARE FINISHED\nYou began this piece early. Your copy is now on the final version of the code, without your commits. They are {}..{}:\n{}\n{}\nPut your piece on top of this version: bring your commits with git cherry-pick, resolve what conflicts by keeping what the finished pieces do and adding what yours needs, or write the change again where that is simpler. Look at what changed with git diff {} HEAD -- FILE. Then run the tests of your piece and commit. Your card is the same:\n{}",
        kept.start,
        kept.tip,
        kept.subjects.join("\n"),
        conflict,
        kept.start,
        card
    )
}

// The planner helpers of `plan`, reused as they are.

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

/// The fault for a plan with one task over several files: one agent would
/// write everything while the other waits. It names the files, asks for
/// tasks that own different files and run at the same time, and lets the
/// planner answer the same plan again when the work cannot be split.
fn single_task_fault(plan: &Plan) -> String {
    let files = plan.tasks[0]
        .files
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "the plan has one task with these files: {files}, so one agent \
         would write everything while the other waits; split it into tasks \
         that own different files and can run at the same time; if it \
         really cannot be split, answer with the same plan again."
    )
}

/// The kept candidate with the best number: the highest `measure.best`,
/// and on a tie the first kept.
fn best_kept(kept: &[(Plan, Measure)]) -> Option<&(Plan, Measure)> {
    kept.iter().reduce(|best, candidate| {
        if candidate.1.best > best.1.best {
            candidate
        } else {
            best
        }
    })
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

/// The arguments: --repo DIR, --home DIR, --agent-bin FILE, --url-a URL and
/// --url-b URL, all optional with the defaults of [`crate::defaults`], and
/// one positional GOAL, required. The one parser of [`crate::args`] reads
/// them: Err with the usage when the GOAL is missing or a flag's value is
/// missing, an Err naming the second positional when there are two, and an
/// Err naming an unknown option with the usage.
fn parse(args: &[String]) -> Result<(String, Option<PathBuf>, String, String, String, String), String> {
    let parsed = crate::args::parse(
        args,
        &["--repo", "--home", "--agent-bin", "--url-a", "--url-b"],
        USAGE,
    )?;
    let goal = parsed
        .positional
        .clone()
        .ok_or_else(|| USAGE.to_string())?;
    let repo = match crate::args::last_of(&parsed, "--repo") {
        Some(repo) => repo,
        None => defaults::default_repo(&current_dir()?).display().to_string(),
    };
    let home = crate::args::last_of(&parsed, "--home").map(PathBuf::from);
    let bin = match crate::args::last_of(&parsed, "--agent-bin") {
        Some(bin) => bin,
        None => defaults::default_agent_bin(&current_exe()?).display().to_string(),
    };
    let url_a = crate::args::last_of(&parsed, "--url-a")
        .unwrap_or_else(|| defaults::DEFAULT_URL_A.to_string());
    let url_b = crate::args::last_of(&parsed, "--url-b")
        .unwrap_or_else(|| defaults::DEFAULT_URL_B.to_string());
    Ok((repo, home, bin, url_a, url_b, goal))
}

fn current_dir() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("cannot read the current dir: {e}"))
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot read the current exe: {e}"))
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_out(dir, args)?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn config_get(dir: &Path, key: &str) -> Result<Option<String>, String> {
    let out = git_out(dir, &["config", "--get", key])?;
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_string()));
    }
    // git config exits 1 when the key is not set: nothing there.
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    Err(fail_text(&["config", "--get", key], &out))
}

fn git_out(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run git {:?} in {}: {e}", args, dir.display()))
}

fn fail_text(args: &[&str], out: &std::process::Output) -> String {
    format!(
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    )
}

/// The host and port of an http:// URL, port 80 when it has none; None for
/// any other URL, which is not checked.
fn http_target(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let hostport = rest.split(['/', '?', '#']).next()?.to_string();
    if hostport.is_empty() {
        return None;
    }
    let has_port = hostport.rsplit_once(':').is_some_and(|(_, port)| {
        !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
    });
    Some(if has_port {
        hostport
    } else {
        format!("{hostport}:80")
    })
}

fn connect(target: &str) -> Result<(), String> {
    let addrs = target.to_socket_addrs().map_err(|e| e.to_string())?;
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e.to_string()),
        }
    }
    Err(last.unwrap_or_else(|| "no address".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The work-ahead prompt of the two forms: form b — the piece was being
    /// written — carries the brief of the other agent under THE CARD OF THE
    /// OTHER AGENT and the briefs of the tasks that need that piece under
    /// PIECES THAT WAIT FOR THAT ONE, "none" when no task waits; form a —
    /// nobody had started the piece — carries the agent's own brief under
    /// THE CARD OF THIS PIECE, names the piece the other agent writes, and
    /// has no waiting section and no AHEAD.md.
    #[test]
    fn the_ahead_prompt_carries_the_card_and_the_waiting_briefs() {
        let plan = Plan::parse(
            r#"{"goal":"ship","tasks":[
                {"title":"one","request":"r one","files":["a.txt"],"minutes":1,"review":false,"gives":"gives one"},
                {"title":"two","request":"r two","files":["b.txt"],"minutes":1,"review":false,"needs":[0]},
                {"title":"three","request":"r three","files":["c.txt"],"minutes":1,"review":false}
            ]}"#,
        )
        .unwrap();
        // Form b: the piece the other agent writes is `two`.
        let prompt = ahead_prompt(&plan, 0, true, Some(1));
        assert!(
            prompt.contains(
                "THE CARD OF THE OTHER AGENT (its orders, not yours)\nGOAL OF THE WHOLE PLAN\nship"
            ),
            "the card is not the brief: {prompt}"
        );
        assert!(prompt.contains("YOUR TASK: one\nr one"), "the card: {prompt}");
        let waiting = prompt
            .split_once("PIECES THAT WAIT FOR THAT ONE\n")
            .and_then(|(_, rest)| rest.split_once("\n\nHOW TO CHOOSE"))
            .map(|(waiting, _)| waiting)
            .unwrap_or_else(|| panic!("no WAITING section: {prompt}"));
        // Task two needs piece 0: its brief is listed; task three does not.
        assert!(
            waiting.contains("YOUR TASK: two\nr two"),
            "the waiting task is not listed: {waiting}"
        );
        assert!(
            !waiting.contains("YOUR TASK: three"),
            "a task that does not wait is listed: {waiting}"
        );
        // No task waits for piece 2: the word "none".
        let prompt = ahead_prompt(&plan, 2, true, None);
        assert!(
            prompt.contains("PIECES THAT WAIT FOR THAT ONE\nnone\n"),
            "no waiting piece says none: {prompt}"
        );
        // Form a: the piece nobody had started is `three`, and the other
        // agent writes `two` now.
        let prompt = ahead_prompt(&plan, 2, false, Some(1));
        assert!(
            prompt.starts_with(
                "Nobody has started this piece. The other agent will receive what you do as the beginning of its work."
            ),
            "form a does not open with its text: {prompt}"
        );
        assert!(
            prompt.contains(
                "THE CARD OF THIS PIECE (your orders)\nGOAL OF THE WHOLE PLAN\nship"
            ),
            "form a does not carry the agent's own card: {prompt}"
        );
        assert!(prompt.contains("YOUR TASK: three\nr three"), "form a card: {prompt}");
        assert!(
            prompt.contains("The other agent is writing two right now"),
            "form a does not name the piece being written: {prompt}"
        );
        // The bullet on the files of the piece being written: names the
        // piece, and the old prohibition on its files is in no form.
        assert!(
            prompt.contains(
                "- The other agent is writing two right now, and it may be in the same files as this piece. That is expected: you work in your own copy, so change every file that this piece needs. Leave the part that belongs to two as it is, and use the names and signatures that it will leave, as your card gives them.\n"
            ),
            "form a lacks the new bullet with the title of the piece being written: {prompt}"
        );
        assert!(
            !prompt.to_lowercase().contains("never of its files"),
            "the old prohibition on the files is still in the prompt: {prompt}"
        );
        assert!(
            !prompt.contains("PIECES THAT WAIT FOR THAT ONE"),
            "form a carries a waiting section: {prompt}"
        );
        assert!(
            !prompt.contains("AHEAD.md"),
            "form a carries the AHEAD.md line: {prompt}"
        );
        assert!(
            !ahead_prompt(&plan, 0, true, None).contains("AHEAD.md"),
            "form b carries the AHEAD.md line"
        );
    }

    /// The block before the card of an early write: the pieces below, one
    /// "- title" line each, and the rules of the unfinished copy, as they
    /// are.
    #[test]
    fn early_block_names_the_pieces_below_it() {
        assert_eq!(
            early_block(&["one".to_string(), "two".to_string()]),
            "YOU BEGIN EARLY\n\
The other agent has not finished these pieces yet, and your piece is built on top of them:\n\
- one\n\
- two\n\
Your copy holds what it had a moment ago. If the last commit is \"the draft of the other agent\", that is unfinished work: it may not compile yet. It is not yours: do not finish it, correct it or commit it again.\n\
- Do your whole piece as your card says. You may change the files that your card names, also when the other agent is in them: each works in its own copy.\n\
- Touch only the lines that your piece needs, and keep your change apart from the code of those pieces. The program will put your commits on top of their final version.\n\
- For what those pieces will leave, use the names and signatures that your card gives.\n\
- If something does not compile because of the unfinished part, write your code and its tests anyway, commit, and say in the commit message what you could not run.\n\
- Small commits. Do not rebase, do not change branch main."
        );
    }

    /// The prompt of a settle: the commits of the finished pieces with
    /// their range and subjects, the files the conflict named, and the
    /// card of the piece.
    #[test]
    fn settle_prompt_carries_the_commits_and_the_conflict_files() {
        let kept = Kept {
            start: "abc123def".to_string(),
            tip: "456abc789".to_string(),
            commits: 1,
            files: vec!["shared.txt".to_string()],
            subjects: vec!["fake".to_string()],
        };
        assert_eq!(
            settle_prompt("THE CARD", &kept, &["a.rs".to_string(), "b.rs".to_string()]),
            "THE PIECES BELOW YOURS ARE FINISHED\n\
You began this piece early. Your copy is now on the final version of the code, without your commits. They are abc123def..456abc789:\n\
fake\n\
They conflict in: a.rs, b.rs\n\
Put your piece on top of this version: bring your commits with git cherry-pick, resolve what conflicts by keeping what the finished pieces do and adding what yours needs, or write the change again where that is simpler. Look at what changed with git diff abc123def HEAD -- FILE. Then run the tests of your piece and commit. Your card is the same:\n\
THE CARD"
        );
    }

    /// With no conflict files a piece below was set aside: the prompt says
    /// so in its place.
    #[test]
    fn settle_prompt_says_the_set_aside_when_no_piece_conflicts() {
        let kept = Kept {
            start: "abc123def".to_string(),
            tip: "456abc789".to_string(),
            commits: 1,
            files: vec!["shared.txt".to_string()],
            subjects: vec!["fake".to_string()],
        };
        let prompt = settle_prompt("THE CARD", &kept, &[]);
        assert!(
            prompt.contains(
                "A piece that yours was built on was set aside: its code is not here. Do your piece without it where you can, and say what is missing."
            ),
            "the set-aside text is not in: {prompt}"
        );
        assert!(
            !prompt.contains("They conflict in:"),
            "a conflict line is in: {prompt}"
        );
    }

    /// The LEFT lines of an answer: kept when they say something, joined
    /// with "; "; none for empty text or when the first word is
    /// "nothing"/"none", in any case, with or without a final dot.
    #[test]
    fn left_undone_reads_the_left_lines() {
        assert_eq!(
            left_undone("done.\nLEFT: the tests of crate x\nnext"),
            Some("the tests of crate x".to_string())
        );
        assert_eq!(left_undone("LEFT: a\nLEFT: b"), Some("a; b".to_string()));
        assert_eq!(left_undone("LEFT:  a  "), Some("a".to_string()));
        assert_eq!(left_undone("LEFT:\nLEFT:   \nLEFT: nothing.\nLEFT: none"), None);
        assert_eq!(left_undone("LEFT: Nothing in this piece is undone"), None);
        assert_eq!(left_undone("no lines here"), None);
    }

    /// The id has the form session-8-4-4-4-12 lowercase hex, the version
    /// nibble is 4, the variant nibble 8, 9, a or b, and two calls give
    /// different ids.
    #[test]
    fn new_session_id_has_the_uuid_v4_form_and_is_unique() {
        let a = new_session_id().unwrap();
        let b = new_session_id().unwrap();
        assert_ne!(a, b, "two ids are the same: {a}");
        for id in [&a, &b] {
            let rest = id
                .strip_prefix("session-")
                .unwrap_or_else(|| panic!("no session- prefix: {id}"));
            let parts: Vec<&str> = rest.split('-').collect();
            assert_eq!(parts.len(), 5, "not 8-4-4-4-12: {id}");
            for (part, len) in parts.iter().zip([8, 4, 4, 4, 12]) {
                assert_eq!(part.len(), len, "a group has the wrong length: {id}");
                assert!(
                    part.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
                    "a group is not lowercase hex: {id}"
                );
            }
            assert_eq!(
                parts[2].chars().next().unwrap(),
                '4',
                "the version nibble is not 4: {id}"
            );
            assert!(
                matches!(parts[3].chars().next().unwrap(), '8'..='9' | 'a' | 'b'),
                "the variant nibble is not 8, 9, a or b: {id}"
            );
        }
    }
}