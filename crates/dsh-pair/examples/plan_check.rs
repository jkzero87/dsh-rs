//! plan_check — reads the plan JSON file given as the first argument and
//! prints what `Plan::parse` and `Plan::measure` say. With faults it prints
//! one per line and exits with an error; without faults it prints the goal,
//! every task (id, minutes, needs, files, title), the total, the longest
//! with its chain, the best with two decimals and an x, and the hubs.
//!
//! Run it with `cargo run --offline -p dsh-pair --example plan_check -- plan.json`.

use dsh_pair::plan::Plan;
use std::process::ExitCode;

fn main() -> ExitCode {
    let path = match std::env::args().nth(1) {
        Some(path) => path,
        None => {
            eprintln!("usage: plan_check <plan.json>");
            return ExitCode::FAILURE;
        }
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let plan = match Plan::parse(&text) {
        Ok(plan) => plan,
        Err(faults) => {
            for fault in faults {
                println!("{fault}");
            }
            return ExitCode::FAILURE;
        }
    };
    let measure = plan.measure();
    println!("goal: {}", plan.goal);
    for (id, task) in plan.tasks.iter().enumerate() {
        println!(
            "task {id}: {} min, needs {:?}, files {:?}, \"{}\"",
            task.minutes, task.needs, task.files, task.title
        );
    }
    println!("total {}", measure.total);
    println!("longest {}, chain {:?}", measure.longest, measure.chain);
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
    ExitCode::SUCCESS
}