//! The time of a replay: working, waiting and dead add up to the run, and
//! one hand-made run per cause of a wait, with the expected minutes.

use dsh_pair::replay::{self, Choices, ReplayTask};

fn task(files: &[&str], needs: Vec<usize>, review: bool, write_min: f64) -> ReplayTask {
    ReplayTask {
        title: "task".to_string(),
        files: files.iter().map(|f| f.to_string()).collect(),
        needs,
        review,
        write_min,
        review_min: if review { 2.0 } else { 0.0 },
    }
}

fn quiet(tasks: usize) -> Choices {
    Choices::quiet(tasks)
}

/// A small generator, the same as the one in boards.rs.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed ^ 0x5DEECE66D)
    }
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x << 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[test]
fn working_waiting_and_dead_add_up_to_the_run() {
    let mut rng = Rng::new(0x2026_1228);
    for run in 0..300 {
        let count = 1 + rng.below(10) as usize; // 1 to 10 tasks
        let mut tasks: Vec<ReplayTask> = Vec::new();
        let mut faults = Vec::new();
        let mut extra_files = Vec::new();
        for id in 0..count {
            let want = 1 + rng.below(2) as usize;
            let mut fs: Vec<String> = Vec::new();
            while fs.len() < want {
                let f = format!("f{}", rng.below(5));
                if !fs.contains(&f) {
                    fs.push(f);
                }
            }
            let mut needs: Vec<usize> = Vec::new();
            if id > 0 && rng.chance(40) {
                let lo = id.saturating_sub(3);
                let span = id - lo;
                let want = (1 + rng.below(2) as usize).min(span);
                while needs.len() < want {
                    let c = lo + rng.below(span as u64) as usize;
                    if !needs.contains(&c) {
                        needs.push(c);
                    }
                }
            }
            let review = rng.chance(50);
            tasks.push(ReplayTask {
                title: format!("task {id}"),
                files: fs.clone(),
                needs,
                review,
                write_min: 1.0 + rng.below(4) as f64,
                review_min: if review { 1.0 + rng.below(3) as f64 } else { 0.0 },
            });
            faults.push(rng.chance(40));
            if rng.chance(30) {
                let mut extra = Vec::new();
                loop {
                    let f = format!("f{}", rng.below(5));
                    if !fs.contains(&f) {
                        extra.push(f);
                        break;
                    }
                }
                extra_files.push(extra);
            } else {
                extra_files.push(Vec::new());
            }
        }
        // Sessions die often here: the dead time must add up too.
        let mut deaths = Vec::new();
        for agent in [dsh_pair::Agent::A, dsh_pair::Agent::B] {
            if rng.chance(40) {
                deaths.push((agent, rng.below(60) as f64));
            }
        }
        let choices = Choices {
            faults,
            extra_files,
            join_fails: (0..30).map(|_| rng.chance(10)).collect(),
            deaths,
        };
        let result = replay::run(&tasks, &choices);
        for (slot, time) in result.agent_time.iter().enumerate() {
            let sum = time.working + time.waiting + time.dead;
            assert!(
                (sum - result.minutes).abs() < 0.01,
                "run {run}: agent slot {slot}: {:.4} + {:.4} + {:.4} = {:.4}, run {:.4}",
                time.working,
                time.waiting,
                time.dead,
                sum,
                result.minutes
            );
            // The waiting minutes are the sum of the causes.
            let cause_sum: f64 = result.waits[slot].minutes.iter().sum();
            assert!((cause_sum - time.waiting).abs() < 1e-9, "run {run}: slot {slot}");
        }
    }
}

#[test]
fn behind_other_counts_the_wait_behind_the_other_agent() {
    // Task 0 on "a", reviewed, written by A; task 1 on "a" too. B waits
    // behind A's open task 0 while task 1 is Ready; the first join fails,
    // so task 1 is fixed and the second join joins both.
    let tasks = vec![
        task(&["a"], vec![], true, 5.0),
        task(&["a"], vec![], false, 5.0),
    ];
    let choices = Choices {
        join_fails: vec![true, false],
        ..quiet(2)
    };
    let run = replay::run(&tasks, &choices);

    // The run lasts 17.8 minutes. A: no_ready 0 to 3.3; behind_other 0;
    // in_order 0; the_end 1.5.
    let a = run.waits[0].clone();
    assert!((a.minutes[replay::Cause::BehindOther.index()] - 0.0).abs() < 1e-9);
    assert!((a.minutes[replay::Cause::InOrder.index()] - 0.0).abs() < 1e-9);
    assert!((a.minutes[replay::Cause::NoReady.index()] - 3.3).abs() < 1e-9);
    assert!((a.minutes[replay::Cause::TheEnd.index()] - 1.5).abs() < 1e-9);
    // B: no_ready 0 to 6.6; behind_other 6.6 to 8.3 behind A's writing of
    // task 0; the_end 7.5.
    let b = run.waits[1].clone();
    assert!(
        (b.minutes[replay::Cause::BehindOther.index()] - 1.7).abs() < 1e-9,
        "behind_other: {}",
        b.minutes[replay::Cause::BehindOther.index()]
    );
    assert!((b.minutes[replay::Cause::InOrder.index()] - 0.0).abs() < 1e-9);
    assert!((b.minutes[replay::Cause::NoReady.index()] - 6.6).abs() < 1e-9);
    assert!((b.minutes[replay::Cause::TheEnd.index()] - 7.5).abs() < 1e-9);
    // One separate behind_other wait, its median, and its state: task 0 is
    // Writing while B waits for it.
    assert_eq!(b.behind_other_waits, 1);
    assert!((b.behind_other_median - 1.7).abs() < 1e-9);
    assert!(
        (b.behind_other_states[replay::WaitState::Writing.index()] - 1.7).abs() < 1e-9
    );
    // The behind_other segments of the run: one segment of B, 1.7 minutes
    // (6.6 to 8.3), the waiting task 1, held by the open task 0 of A while
    // A writes it; A has none. The minutes add up to the behind_other total.
    assert_eq!(run.behind_other_segments.len(), 1);
    let seg = &run.behind_other_segments[0];
    assert_eq!(seg.agent, dsh_pair::Agent::B);
    assert!((seg.minutes - 1.7).abs() < 1e-9, "minutes: {}", seg.minutes);
    assert_eq!(seg.task, 1);
    assert_eq!(seg.holders, vec![0]);
    assert_eq!(seg.state, replay::WaitState::Writing);
    let seg_sum: f64 = run.behind_other_segments.iter().map(|s| s.minutes).sum();
    let total: f64 = run
        .waits
        .iter()
        .map(|w| w.minutes[replay::Cause::BehindOther.index()])
        .sum();
    assert!((seg_sum - total).abs() < 1e-9, "segments {seg_sum}, total {total}");
}

#[test]
fn in_order_counts_the_wait_for_a_stuck_need() {
    // Five tasks on "a", "b", "c", "d", "a". The two joins of task 0 fail:
    // it is fixed, joins again and is Stuck. Task 4, on "a" like task 0, is
    // the last to prepare and becomes Ready only after task 0 is Stuck; an
    // older Stuck task holding it back, both agents wait in_order until a
    // person resolves task 0 and task 4 is written.
    let tasks = vec![
        task(&["a"], vec![], false, 3.0),
        task(&["b"], vec![], false, 3.0),
        task(&["c"], vec![], false, 3.0),
        task(&["d"], vec![], false, 3.0),
        task(&["a"], vec![], false, 3.0),
    ];
    let choices = Choices {
        join_fails: vec![true, true],
        ..quiet(5)
    };
    let run = replay::run(&tasks, &choices);

    // Both agents wait in_order from task 4 becoming Ready (16.5) to the
    // resolve of task 0 (24.1): 7.6 minutes each. The run lasts 28.6.
    assert!((run.minutes - 28.6).abs() < 1e-9);
    for slot in 0..2 {
        let w = run.waits[slot].clone();
        assert!(
            (w.minutes[replay::Cause::InOrder.index()] - 7.6).abs() < 1e-9,
            "slot {slot}: in_order {}",
            w.minutes[replay::Cause::InOrder.index()]
        );
    }
}

#[test]
fn no_ready_counts_the_wait_while_a_task_prepares() {
    // One task on "a", not reviewed, written by A. B waits no_ready while
    // the task prepares (0 to 3.3); once A writes it no task is Ready and
    // none is left to prepare, so B waits the_end (3.3 to 6.8).
    let tasks = vec![task(&["a"], vec![], false, 2.0)];
    let run = replay::run(&tasks, &quiet(1));

    // A: no_ready 0 to 3.3; working 3.3 to 5.3; the_end 5.3 to 6.8.
    let a = run.waits[0].clone();
    assert!((a.minutes[replay::Cause::NoReady.index()] - 3.3).abs() < 1e-9);
    assert!((a.minutes[replay::Cause::TheEnd.index()] - 1.5).abs() < 1e-9);
    // B: no_ready 0 to 3.3: 3.3; the_end 3.3 to 6.8: 3.5.
    let b = run.waits[1].clone();
    assert!(
        (b.minutes[replay::Cause::NoReady.index()] - 3.3).abs() < 1e-9,
        "no_ready: {}",
        b.minutes[replay::Cause::NoReady.index()]
    );
    assert!((b.minutes[replay::Cause::TheEnd.index()] - 3.5).abs() < 1e-9);
    assert!((run.minutes - 6.8).abs() < 1e-9);
}

#[test]
fn the_end_counts_the_wait_when_nothing_is_left() {
    // One task on "a", not reviewed, written by A. After it is written and
    // joins, no task is Ready and none is left to prepare: both agents wait
    // the_end from 5.3 to the end at 6.8 (A), and from 3.3 (B).
    let tasks = vec![task(&["a"], vec![], false, 2.0)];
    let run = replay::run(&tasks, &quiet(1));

    let a = run.waits[0].clone();
    let b = run.waits[1].clone();
    assert!(
        (a.minutes[replay::Cause::TheEnd.index()] - 1.5).abs() < 1e-9,
        "A the_end: {}",
        a.minutes[replay::Cause::TheEnd.index()]
    );
    assert!(
        (b.minutes[replay::Cause::TheEnd.index()] - 3.5).abs() < 1e-9,
        "B the_end: {}",
        b.minutes[replay::Cause::TheEnd.index()]
    );
    assert!((run.minutes - 6.8).abs() < 1e-9);
}