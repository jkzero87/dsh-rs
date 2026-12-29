//! history — replays the repo's real history on the dsh-pair rules, with the
//! virtual clock of [`dsh_pair::replay`].
//!
//! The tasks come from `git log --reverse --no-merges` over a range (default
//! `6caccf1^..ef0e9d4`); the files and the lines of each commit come from
//! `git show --numstat --no-renames --format=`. Results, plans, guides,
//! readmes, lockfiles, logs and the docs and scratch folders are left out,
//! and a commit left with no files is skipped. Needs stay empty: the tasks
//! only know their files.
//!
//! Writing minutes come from the lines added plus deleted (a binary file
//! counts 0): under 40, 1.2; under 150, 3.5; under 400, 5.3; more, 9. A task
//! under 60 lines is not reviewed; the others are reviewed for 63% of the
//! writing, kept between 2 and 11 minutes.
//!
//! Run it with `cargo run --release -p dsh-pair --example history`; add
//! `--all` to print every event, or a git range as the first argument.
//!
//! After the events it prints the time of the run: the total, the working
//! and waiting hours of A and of B, the causes of the waiting in hours and
//! in percent, and the split of behind_other by the state of the task it
//! waits for.
//!
//! The tasks and the excluded files are shared with `pair_history` through
//! [`history_tasks`].

mod history_tasks;

use dsh_pair::replay::{self, Choices, ReplayTask};
use dsh_pair::Agent;
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let all = args.iter().any(|a| a == "--all");
    let range = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| history_tasks::DEFAULT_RANGE.to_string());

    let tasks = build_tasks(&range);
    let run = replay::run(&tasks, &Choices::quiet(tasks.len()));

    let shown: Vec<&replay::Event> = if all {
        run.events.iter().collect()
    } else {
        run.events.iter().rev().take(40).rev().collect()
    };
    for event in shown {
        let subject: String = event.subject.chars().take(60).collect();
        println!(
            "{:8.1} {:?} {:7} {:?} {}",
            event.minute,
            event.agent,
            event.kind.word(),
            event.ids,
            subject
        );
    }

    println!("{} tasks", tasks.len());
    println!("two agents: {:.1} h", run.minutes / 60.0);
    let write_sum: f64 = tasks.iter().map(|t| t.write_min).sum();
    let review_sum: f64 = tasks.iter().map(|t| t.review_min).sum();
    let one_agent = (replay::PREP_MIN + write_sum + review_sum) / 60.0;
    println!("one agent doing everything: {:.1} h", one_agent);

    // The time of the run: total, and the working and waiting hours of each
    // agent.
    println!("total: {:.1} h", run.minutes / 60.0);
    for (agent, time) in [Agent::A, Agent::B].into_iter().zip(run.agent_time) {
        println!(
            "{agent:?}: {:.1} h working, {:.1} h waiting",
            time.working / 60.0,
            time.waiting / 60.0
        );
    }

    // The causes of all the waiting, in hours and in percent of all waiting.
    let all_waiting: f64 = run.agent_time.iter().map(|t| t.waiting).sum();
    for cause in [
        replay::Cause::BehindOther,
        replay::Cause::InOrder,
        replay::Cause::NoReady,
        replay::Cause::TheEnd,
    ] {
        let minutes: f64 = run
            .waits
            .iter()
            .map(|w| w.minutes[cause.index()])
            .sum();
        let pct = if all_waiting > 0.0 {
            100.0 * minutes / all_waiting
        } else {
            0.0
        };
        println!("{}: {:.1} h ({:.0}%)", cause.word(), minutes / 60.0, pct);
    }

    // The split of behind_other by the state of the task it waits for, and
    // the count and the median of the waits of each agent.
    for state in [
        replay::WaitState::Writing,
        replay::WaitState::Review,
        replay::WaitState::Fix,
        replay::WaitState::ToJoin,
    ] {
        let minutes: f64 = run
            .waits
            .iter()
            .map(|w| w.behind_other_states[state.index()])
            .sum();
        println!("behind_other {}: {:.1} h", state.word(), minutes / 60.0);
    }
    let counts: Vec<String> = [Agent::A, Agent::B]
        .into_iter()
        .zip(run.waits.iter())
        .map(|(agent, w)| {
            format!(
                "{agent:?} {} (median {:.1} min)",
                w.behind_other_waits, w.behind_other_median
            )
        })
        .collect();
    println!("behind_other waits: {}", counts.join(", "));
}

/// The tasks of the range: the same files and lines as [`history_tasks`],
/// with the minutes of the replay rules.
fn build_tasks(range: &str) -> Vec<ReplayTask> {
    history_tasks::commits(range, Path::new("."))
        .into_iter()
        .map(|c| {
            let write = write_min(c.lines);
            let review = c.lines >= 60;
            ReplayTask {
                title: c.subject,
                files: c.files,
                needs: Vec::new(),
                review,
                write_min: write,
                review_min: if review {
                    (0.63 * write).clamp(2.0, 11.0)
                } else {
                    0.0
                },
            }
        })
        .collect()
}

fn write_min(lines: u64) -> f64 {
    if lines < 40 {
        1.2
    } else if lines < 150 {
        3.5
    } else if lines < 400 {
        5.3
    } else {
        9.0
    }
}