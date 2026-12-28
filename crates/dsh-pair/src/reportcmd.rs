//! reportcmd — the `report` subcommand: it reads home/events.jsonl of a
//! finished or running pair run and prints where the minutes went. One line
//! per task id in ascending order — the title, the agent of its write event
//! or `-`, and the minutes of write, review, fix and join, each with a `*`
//! when the step is still running — then the working and waiting minutes of
//! A and B, the total minutes, and the speed of the run: the serial minutes
//! of one agent doing the same steps one after another, over the total.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

/// The usage of the subcommand.
const USAGE: &str = "usage: dsh-pair report --home DIR";

/// The `report` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let home = parse(args)?;
    let path = Path::new(&home).join("events.jsonl");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let events = parse_events(&text)?;
    let report = Report::build(&events)?;
    report.print();
    Ok(())
}

/// The arguments: only --home DIR, parsed by hand because [`crate::args`]
/// always requires a positional. The last --home wins; a missing value is
/// the usage, an unknown option is an Err naming it with the usage, and any
/// bare word is an Err naming it with the usage.
fn parse(args: Vec<String>) -> Result<String, String> {
    let mut home: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--home" => {
                i += 1;
                home = Some(args.get(i).cloned().ok_or_else(|| USAGE.to_string())?);
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option {other}: {USAGE}"));
            }
            other => return Err(format!("the extra word {other}: {USAGE}")),
        }
        i += 1;
    }
    home.ok_or_else(|| USAGE.to_string())
}

/// The step of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Step {
    Write,
    Review,
    Fix,
    Join,
}

impl Step {
    /// The step of a word of events.jsonl; None when the word is unknown.
    fn from_word(word: &str) -> Option<Step> {
        match word {
            "write" => Some(Step::Write),
            "review" => Some(Step::Review),
            "fix" => Some(Step::Fix),
            "join" => Some(Step::Join),
            _ => None,
        }
    }

    /// The place of the step in the four minutes of a task.
    fn index(self) -> usize {
        match self {
            Step::Write => 0,
            Step::Review => 1,
            Step::Fix => 2,
            Step::Join => 3,
        }
    }
}

/// One valid event line of events.jsonl.
struct Event {
    /// The line number in the file, for the Err of an end with no start.
    line: usize,
    minute: f64,
    agent: char,
    step: Step,
    started: bool,
    id: usize,
    title: String,
}

/// Parses the file: every line is one JSON event. Only the final line is
/// skipped when it cannot be parsed, because the file may be read while it
/// is written; any other fault is an Err naming the line number.
fn parse_events(text: &str) -> Result<Vec<Event>, String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut events = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        match parse_line(i + 1, line) {
            Ok(event) => events.push(event),
            Err(why) => {
                if i + 1 == lines.len() {
                    // The file may be read while it is written: the final
                    // line is skipped when it cannot be parsed.
                    continue;
                }
                return Err(why);
            }
        }
    }
    Ok(events)
}

/// Parses one line: the six fields of an event line. Err names the line.
fn parse_line(n: usize, line: &str) -> Result<Event, String> {
    let bad = |why: String| format!("line {n}: {why}");
    let value: serde_json::Value =
        serde_json::from_str(line).map_err(|e| bad(format!("not JSON: {e}")))?;
    let minute = value
        .get("minute")
        .and_then(|v| v.as_f64())
        .ok_or_else(|| bad("field minute is missing or not a number".into()))?;
    let agent_word = value
        .get("agent")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("field agent is missing or not a string".into()))?;
    let agent = match agent_word {
        "A" => 'A',
        "B" => 'B',
        other => return Err(bad(format!("unknown agent {other}"))),
    };
    let step_word = value
        .get("step")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("field step is missing or not a string".into()))?;
    let step = Step::from_word(step_word)
        .ok_or_else(|| bad(format!("unknown step {step_word}")))?;
    let started = value
        .get("started")
        .and_then(|v| v.as_bool())
        .ok_or_else(|| bad("field started is missing or not a boolean".into()))?;
    let id = value
        .get("id")
        .and_then(|v| v.as_u64())
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| bad("field id is missing or not an id".into()))?;
    let title = value
        .get("title")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("field title is missing or not a string".into()))?;
    Ok(Event {
        line: n,
        minute,
        agent,
        step,
        started,
        id,
        title: title.to_string(),
    })
}

/// The report: one entry per task, the working minutes of the two agents,
/// the total minutes and the speed.
struct Report {
    /// One entry per task id that appears in an event, in id order.
    tasks: BTreeMap<usize, Task>,
    /// The working minutes of A and of B: the sum of their step durations.
    working: [f64; 2],
    /// The total minutes: the greatest minute in the file, 0.0 when there
    /// are no valid events.
    total: f64,
    /// The speed: serial minutes over total minutes, 0.0 when the total is 0.
    speed: f64,
}

/// The minutes of one task: the four steps, the agent of its write event and
/// its title.
#[derive(Default)]
struct Task {
    title: Option<String>,
    write_agent: Option<char>,
    minutes: [f64; 4],
    /// True when a step of this task is still running.
    running: [bool; 4],
}

impl Report {
    /// Builds the report from the parsed events: each start is paired with
    /// the next end of the same agent, step and id; an end with no open
    /// start is an Err; a start with no end counts to the greatest minute in
    /// the file and is marked running.
    fn build(events: &[Event]) -> Result<Report, String> {
        // The open starts, by agent, step and id, in file order.
        let mut open: HashMap<(char, Step, usize), VecDeque<f64>> = HashMap::new();
        let mut tasks: BTreeMap<usize, Task> = BTreeMap::new();
        let mut working = [0.0f64; 2];
        let mut total = 0.0f64;
        for event in events {
            total = total.max(event.minute);
            let slot = if event.agent == 'A' { 0 } else { 1 };
            let key = (event.agent, event.step, event.id);
            match event.started {
                true => open.entry(key).or_default().push_back(event.minute),
                false => {
                    let start = open
                        .get_mut(&key)
                        .and_then(|starts| starts.pop_front())
                        .ok_or_else(|| {
                            format!("line {}: an end with no open start", event.line)
                        })?;
                    let minutes = event.minute - start;
                    working[slot] += minutes;
                    let task = tasks.entry(event.id).or_default();
                    if event.step == Step::Write {
                        task.write_agent = Some(event.agent);
                    }
                    task.minutes[event.step.index()] += minutes;
                }
            }
        }
        // The starts with no end count to the greatest minute in the file
        // and are marked running. Keys with an empty queue have every start
        // closed and are left alone.
        for ((agent, step, id), starts) in &open {
            if starts.is_empty() {
                continue;
            }
            let slot = if *agent == 'A' { 0 } else { 1 };
            let task = tasks.entry(*id).or_default();
            if *step == Step::Write {
                task.write_agent = Some(*agent);
            }
            task.running[step.index()] = true;
            for start in starts {
                let minutes = total - *start;
                working[slot] += minutes;
                task.minutes[step.index()] += minutes;
            }
        }
        // The title of each task: the first event of it, in file order.
        for event in events {
            if let Some(task) = tasks.get_mut(&event.id) {
                if task.title.is_none() {
                    task.title = Some(event.title.clone());
                }
            }
        }
        let serial = working[0] + working[1];
        let speed = if total == 0.0 { 0.0 } else { serial / total };
        Ok(Report {
            tasks,
            working,
            total,
            speed,
        })
    }

    /// Prints the report: one line per task id in ascending order, then the
    /// working and waiting minutes of A and B, the total and the speed.
    fn print(&self) {
        for task in self.tasks.values() {
            let agent = task
                .write_agent
                .map(|c| c.to_string())
                .unwrap_or_else(|| "-".to_string());
            let minutes: Vec<String> = (0..4)
                .map(|i| {
                    format!(
                        "{:.1}{}",
                        task.minutes[i],
                        if task.running[i] { "*" } else { "" }
                    )
                })
                .collect();
            println!(
                "{} {} {} {} {} {}",
                task.title.as_deref().unwrap_or("-"),
                agent,
                minutes[0],
                minutes[1],
                minutes[2],
                minutes[3]
            );
        }
        for (slot, letter) in [(0usize, 'A'), (1, 'B')] {
            println!(
                "{letter} working {:.1} waiting {:.1}",
                self.working[slot],
                (self.total - self.working[slot]).max(0.0)
            );
        }
        println!("total {:.1}", self.total);
        println!("speed {:.2}x", self.speed);
    }
}