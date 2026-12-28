//! plan_check — reads the plan JSON file given as the first argument and
//! prints what `Plan::parse` and `Plan::measure` say. With faults it prints
//! one per line and exits with an error; without faults it prints the goal,
//! every task (id, minutes, needs, files, title), what each task gives when
//! it is not empty, the total, the longest with its chain, the best with two
//! decimals and an x, and the hubs. With a second argument, a task id, it
//! prints only `Plan::brief` of that task; an id that is not in the plan is
//! an error message and exit 1.
//!
//! Run it with `cargo run --offline -p dsh-pair --example plan_check -- plan.json [id]`.

use dsh_pair::plan::Plan;
use std::process::ExitCode;

fn main() -> ExitCode {
    let path = match std::env::args().nth(1) {
        Some(path) => path,
        None => {
            eprintln!("usage: plan_check <plan.json> [task id]");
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
    if let Some(arg) = std::env::args().nth(2) {
        match arg.parse::<usize>() {
            Ok(id) if id < plan.tasks.len() => {
                println!("{}", plan.brief(id));
                return ExitCode::SUCCESS;
            }
            Ok(id) => {
                eprintln!("{path}: task {id} is not in the plan");
                return ExitCode::FAILURE;
            }
            Err(_) => {
                eprintln!("{path}: {arg} is not a task id");
                return ExitCode::FAILURE;
            }
        }
    }
    let measure = plan.measure();
    println!("goal: {}", plan.goal);
    for (id, task) in plan.tasks.iter().enumerate() {
        println!(
            "task {id}: {} min, needs {:?}, files {:?}, \"{}\"",
            task.minutes, task.needs, task.files, task.title
        );
        if !task.gives.trim().is_empty() {
            println!("task {id} gives: {}", task.gives);
        }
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