//! The rules on whole boards: the file-order and tie scenarios, the fault on
//! top of a second writing, two failed joins, the three states of a dropped
//! session, the proves scenarios, and one random run of 10,000 boards with a
//! fixed seed.

use dsh_pair::replay::{self, Choices, ReplayTask};
use dsh_pair::{Agent, Board, Join, Order, State};

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn add(b: &mut Board, f: &[&str], needs: Vec<usize>, review: bool) -> usize {
    b.add("task", files(f), needs, review).unwrap()
}

#[test]
fn a_task_on_a_file_a_has_open_goes_to_a_and_never_to_b() {
    let mut b = Board::new();
    add(&mut b, &["shared.rs"], vec![], false); // 0
    add(&mut b, &["shared.rs"], vec![], false); // 1, the same file
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 open on A's line
    // A keeps the file order: 1 is tied to the open 0, which A wrote.
    assert_eq!(b.next(Agent::A), Order::Write(1));
    // B never takes it: the open tie is by A, so neither rule 3 nor 4 fits.
    assert_eq!(b.next(Agent::B), Order::Wait);
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    assert_eq!(b.line(Agent::A), &[0, 1]);
    assert_eq!(b.line(Agent::B), Vec::<usize>::new());
}

#[test]
fn a_task_tied_to_open_tasks_of_both_agents_waits_until_one_side_joins() {
    let mut b = Board::new();
    add(&mut b, &["x.rs"], vec![], false); // 0, A writes it
    add(&mut b, &["y.rs"], vec![], false); // 1, B writes it
    add(&mut b, &["x.rs", "y.rs"], vec![], false); // 2, tied to both
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 open, written by A
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap(); // 1 open, written by B
    // 2 is tied to open tasks of both agents: nobody may write it yet.
    assert_eq!(b.next(Agent::A), Order::Wait);
    assert_eq!(b.next(Agent::B), Order::Wait);
    // A's side joins first (its first id is lower), then B may write 2.
    let join = b.next_join().unwrap();
    assert_eq!(join, Join { agent: Agent::A, count: 1 });
    b.joined(join).unwrap();
    assert_eq!(b.state(0), State::Joined);
    assert_eq!(b.next(Agent::A), Order::Wait);
    assert_eq!(b.next(Agent::B), Order::Write(2));
}

#[test]
fn an_agent_goes_on_with_its_module_when_a_lower_id_of_a_new_module_is_free() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, module 0
    add(&mut b, &["b.rs"], vec![], false); // 1, module 1
    add(&mut b, &["a.rs"], vec![], false); // 2, module 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // A's last piece is in module 0
    // 1 is in a module nobody has started, with a lower id than 2; A goes
    // on with its own module anyway, and B takes the new one.
    assert_eq!(b.next(Agent::A), Order::Write(2));
    assert_eq!(b.next(Agent::B), Order::Write(1));
}

#[test]
fn an_agent_takes_a_piece_of_the_other_agent_module_rather_than_wait() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, module 0
    add(&mut b, &["a.rs"], vec![], false); // 1, module 0
    add(&mut b, &["b.rs"], vec![], false); // 2, module 1
    add(&mut b, &["c.rs"], vec![], false); // 3, module 2
    // B writes 0 and it joins: module 0 is started by B.
    b.start(Agent::B, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    let join = b.next_join().unwrap();
    b.joined(join).unwrap();
    // A writes 2 and B writes 3: every module is now started, and A's last
    // piece is in module 1.
    b.start(Agent::A, Order::Write(2)).unwrap();
    b.written(2, vec![]).unwrap();
    b.start(Agent::B, Order::Write(3)).unwrap();
    b.written(3, vec![]).unwrap();
    // A has nothing in its module and no unstarted module; task 1 of B's
    // module 0 is free, and A takes it rather than wait.
    assert_eq!(b.next(Agent::A), Order::Write(1));
}

#[test]
fn a_fault_found_after_a_second_task_was_written_on_top_joins_both_together() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    add(&mut b, &["b.rs"], vec![], true); // 1, written on top of 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToReview, line A [0]
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap(); // 1 ToReview, line A [0, 1]
    // B reviews 0 and finds faults; 1 is clean.
    b.start(Agent::B, Order::Review(0)).unwrap();
    b.reviewed(0, true).unwrap(); // 0 ToFix
    b.start(Agent::B, Order::Review(1)).unwrap();
    b.reviewed(1, false).unwrap(); // 1 ToJoin
    // 0 is ToFix: the start of the line stops before it, nothing joins.
    assert_eq!(b.next_join(), None);
    // A fixes 0: the id goes again to the end of the line; both are ToJoin.
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    // One join now carries the whole line: both tasks leave together.
    let join = b.next_join().unwrap();
    assert_eq!(join, Join { agent: Agent::A, count: 3 });
    b.joined(join).unwrap();
    assert_eq!(b.state(0), State::Joined);
    assert_eq!(b.state(1), State::Joined);
    assert_eq!(b.line(Agent::A), Vec::<usize>::new());
}

#[test]
fn two_failed_joins_stuck_the_writer_and_the_other_agent_goes_on() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, A writes it
    add(&mut b, &["b.rs"], vec![], true); // 1, B writes it, A reviews it
    add(&mut b, &["c.rs"], vec![], false); // 2, the other agent goes on with it
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToJoin, line A [0]
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap(); // 1 ToReview, line B [1]
    // 0 fails its join twice: ToFix, fixed, and Stuck on the second fail.
    let first = b.next_join().unwrap();
    assert_eq!(first, Join { agent: Agent::A, count: 1 });
    b.join_failed(first).unwrap();
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap(); // line A [0, 0]
    let second = b.next_join().unwrap();
    assert_eq!(second, Join { agent: Agent::A, count: 2 });
    b.join_failed(second).unwrap();
    assert_eq!(b.state(0), State::Stuck);
    // The writer of the Stuck task only reviews: task 1, written by B.
    assert_eq!(b.next(Agent::A), Order::Review(1));
    // The other agent goes on: task 2 is tied to no open task.
    assert_eq!(b.next(Agent::B), Order::Write(2));
}

#[test]
fn dropped_puts_its_writing_reviewing_and_fixing_back() {
    // Writing goes back to Ready without writer.
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    b.start(Agent::A, Order::Write(0)).unwrap(); // A is Writing 0
    assert_eq!(b.state(0), State::Writing);
    b.dropped(Agent::A);
    assert_eq!(b.state(0), State::Ready);
    assert_eq!(b.writer(0), None);

    // Reviewing goes back to ToReview: B was reviewing A's task.
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0, writer A
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToReview
    b.start(Agent::B, Order::Review(0)).unwrap(); // B is Reviewing 0
    assert_eq!(b.state(0), State::Reviewing);
    b.dropped(Agent::B);
    assert_eq!(b.state(0), State::ToReview);

    // Fixing goes back to ToFix: A was fixing its own task.
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0, writer A
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToReview
    b.start(Agent::B, Order::Review(0)).unwrap();
    b.reviewed(0, true).unwrap(); // 0 ToFix
    b.start(Agent::A, Order::Fix(0)).unwrap(); // A is Fixing 0
    assert_eq!(b.state(0), State::Fixing);
    b.dropped(Agent::A);
    assert_eq!(b.state(0), State::ToFix);
}

// The join-waits rule: a join that could start now waits while both agents
// have work, and runs as soon as one agent is idle or another piece needs a
// piece of another module.

#[test]
fn join_waits_holds_while_both_agents_have_work_and_runs_when_one_is_idle() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["b.rs"], vec![], false); // 1
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.start(Agent::B, Order::Write(1)).unwrap();
    // Both agents are in a step: the join waits while both have work.
    assert!(b.join_waits());
    // A is idle now — in no step and next gives it Wait — so the join runs.
    b.written(0, vec![]).unwrap();
    assert!(!b.join_waits());
    // An agent with an order has work too: A may write 2 now, while B is
    // still in a step, so the wait holds.
    add(&mut b, &["c.rs"], vec![], false); // 2
    assert_eq!(b.next(Agent::A), Order::Write(2));
    assert!(b.join_waits());
}

#[test]
fn join_waits_never_waits_when_no_agent_can_start_one() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    // No agent is in a step and no agent can start one: both are idle, and
    // the join never waits.
    assert_eq!(b.next(Agent::A), Order::Wait);
    assert_eq!(b.next(Agent::B), Order::Wait);
    assert!(!b.join_waits());
}

#[test]
fn join_waits_runs_at_once_when_a_ready_task_needs_a_to_join_piece() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, module 0
    add(&mut b, &["b.rs"], vec![], false); // 1, module 1
    add(&mut b, &["c.rs"], vec![], false); // 2, module 2
    add(&mut b, &["d.rs"], vec![], false); // 3, module 3
    add(&mut b, &["e.rs"], vec![0], false); // 4, needs 0: tied to it
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToJoin, line A [0]
    // A goes on with 1 and B with 2: both have work, and 4 is Ready, tied
    // to the ToJoin 0 of another module, so the join runs at once.
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.start(Agent::B, Order::Write(2)).unwrap();
    assert_eq!(b.state(4), State::Ready);
    assert!(!b.join_waits());
    // The tie stays while 0 is ToJoin and 4 is Ready: the join still runs.
    b.written(1, vec![]).unwrap();
    b.written(2, vec![]).unwrap();
    assert!(!b.join_waits());
    // When 0 is no longer ToJoin the tie is gone, and both agents have
    // work: the wait holds.
    b.join_failed(Join { agent: Agent::A, count: 1 }).unwrap();
    assert_eq!(b.state(0), State::ToFix);
    assert!(b.join_waits());
}

// The random run: a small generator, a fixed seed, and the four invariants
// on every one of the 10,000 boards.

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
        x ^= x >> 27;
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
fn ten_thousand_random_boards_hold_the_invariants() {
    let mut rng = Rng::new(0x2026_1225);
    for run in 0..10_000 {
        let count = 1 + rng.below(14) as usize; // 1 to 14 tasks
        let mut tasks: Vec<ReplayTask> = Vec::new();
        let mut faults = Vec::new();
        let mut extra_files = Vec::new();
        for id in 0..count {
            // One or two files among the six.
            let want = 1 + rng.below(2) as usize;
            let mut fs: Vec<String> = Vec::new();
            while fs.len() < want {
                let f = format!("f{}", rng.below(6));
                if !fs.contains(&f) {
                    fs.push(f);
                }
            }
            // Needs among the four ids before this one.
            let mut needs: Vec<usize> = Vec::new();
            if id > 0 && rng.chance(40) {
                let lo = id.saturating_sub(4);
                let span = id - lo;
                // At most `span` distinct needs are available below this id.
                let want = (1 + rng.below(2) as usize).min(span);
                while needs.len() < want {
                    let c = lo + rng.below(span as u64) as usize;
                    if !needs.contains(&c) {
                        needs.push(c);
                    }
                }
            }
            tasks.push(ReplayTask {
                title: format!("task {id}"),
                files: fs.clone(),
                needs,
                review: true,
                write_min: 1.0 + rng.below(4) as f64,
                review_min: 1.0 + rng.below(3) as f64,
            });
            // 40% of the reviews find faults.
            faults.push(rng.chance(40));
            // 30% of the tasks also touch a file they did not declare.
            if rng.chance(30) {
                let mut extra = Vec::new();
                loop {
                    let f = format!("f{}", rng.below(6));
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
        // 10% of the joins fail; 5% of the sessions die.
        let join_fails: Vec<bool> =
            (0..50).map(|_| rng.chance(10)).collect();
        let mut deaths = Vec::new();
        for agent in [Agent::A, Agent::B] {
            if rng.chance(5) {
                deaths.push((agent, rng.below(80) as f64));
            }
        }
        let choices = Choices {
            faults,
            extra_files,
            join_fails,
            deaths,
        };
        let result = replay::run(&tasks, &choices);
        let board = &result.board;

        // Every task ends Joined.
        for id in 0..count {
            assert_eq!(
                board.state(id),
                State::Joined,
                "run {run}: task {id} did not join"
            );
        }
        // Nobody reviews its own work, and a task joins once, after what it
        // needs: record where each task joined.
        let mut joined_at: Vec<Option<(usize, usize)>> = vec![None; count];
        for (ei, event) in result.events.iter().enumerate() {
            if event.kind != replay::Kind::Join {
                if event.kind == replay::Kind::Review {
                    let id = event.ids[0];
                    assert_ne!(
                        board.writer(id),
                        Some(event.agent),
                        "run {run}: {id:?} reviewed its own work"
                    );
                }
                continue;
            }
            for (pos, id) in event.ids.iter().enumerate() {
                // A fix adds the id again, so one join may carry it twice;
                // it must never join in two different events.
                if let Some(previous) = joined_at[*id] {
                    assert_eq!(
                        previous.0, ei,
                        "run {run}: task {id} joined twice"
                    );
                } else {
                    joined_at[*id] = Some((ei, pos));
                }
            }
        }
        for id in 0..count {
            assert!(joined_at[id].is_some(), "run {run}: task {id} never joined");
            for need in &tasks[id].needs {
                let before = joined_at[*need].expect("the need joined");
                let own = joined_at[id].expect("the task joined");
                assert!(
                    before < own,
                    "run {run}: task {id} joined before its need {need}"
                );
            }
        }
    }
}

#[test]
fn a_proving_task_and_what_it_proves_are_written_at_the_same_time_by_different_agents() {
    let mut b = Board::new();
    add(&mut b, &["code.rs"], vec![], false); // 0, the code
    add(&mut b, &["tests.rs"], vec![], false); // 1, the tests
    b.set_proves(1, 0).unwrap();
    // A takes the code, the lowest id. The tests are offered to B, the
    // agent that did not write the code, while A is still writing it.
    assert_eq!(b.next(Agent::A), Order::Write(0));
    b.start(Agent::A, Order::Write(0)).unwrap();
    assert_eq!(b.next(Agent::B), Order::Write(1));
    b.start(Agent::B, Order::Write(1)).unwrap();
    // Both are writing at the same time, by different agents.
    assert_eq!(b.state(0), State::Writing);
    assert_eq!(b.state(1), State::Writing);
    assert_eq!(b.writer(0), Some(Agent::A));
    assert_eq!(b.writer(1), Some(Agent::B));
    // Neither blocks the other: the proves relation never ties them.
    b.written(0, vec![]).unwrap();
    b.written(1, vec![]).unwrap();
    assert_eq!(b.state(0), State::ToJoin);
    assert_eq!(b.state(1), State::ToJoin);
    assert_eq!(b.line(Agent::A), &[0]);
    assert_eq!(b.line(Agent::B), &[1]);
}

#[test]
fn the_tests_never_join_before_what_they_prove_also_when_it_fails_its_join() {
    let mut b = Board::new();
    add(&mut b, &["code.rs"], vec![], false); // 0, the code
    add(&mut b, &["tests.rs"], vec![], false); // 1, the tests
    b.set_proves(1, 0).unwrap();
    // B writes the code, A writes the tests: the tests are offered to the
    // agent that did not write the code.
    assert_eq!(b.next(Agent::B), Order::Write(0));
    b.start(Agent::B, Order::Write(0)).unwrap();
    assert_eq!(b.next(Agent::A), Order::Write(1));
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(0, vec![]).unwrap(); // line B [0], ToJoin
    b.written(1, vec![]).unwrap(); // line A [1], ToJoin
    // The tests cannot join while the code is not Joined: only B's line
    // has a start.
    assert_eq!(b.next_join(), Some(Join { agent: Agent::B, count: 1 }));
    // The code fails its first join: it goes to ToFix, and the tests are
    // still not joinable.
    b.join_failed(Join { agent: Agent::B, count: 1 }).unwrap();
    assert_eq!(b.state(0), State::ToFix);
    assert_eq!(b.next_join(), None);
    // B fixes the code: the join carries it again, still without the
    // tests, which wait for what they prove to be Joined.
    b.start(Agent::B, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    assert_eq!(b.next_join(), Some(Join { agent: Agent::B, count: 2 }));
    b.joined(Join { agent: Agent::B, count: 2 }).unwrap();
    assert_eq!(b.state(0), State::Joined);
    // Now the tests join, after what they prove.
    assert_eq!(b.next_join(), Some(Join { agent: Agent::A, count: 1 }));
    b.joined(Join { agent: Agent::A, count: 1 }).unwrap();
    assert_eq!(b.state(1), State::Joined);
}

/// The crossed-lines example of the fault: code 0 (reviewed), tests 1 proves
/// 0, code 2, tests 3 proves 2, with the two agents overlapping. Line A is
/// [0, 3, 0] because 0 was fixed after its review, line B is [1, 2], all
/// ToJoin. No single line has a start, so [`Board::next_join`] is None
/// forever; the two parts join together and every task ends Joined.
#[test]
fn the_crossed_lines_example_ends_with_every_task_joined() {
    let mut b = Board::new();
    add(&mut b, &["c0"], vec![], true);    // 0 code, reviewed
    add(&mut b, &["t1"], vec![], false);   // 1 tests proves 0
    add(&mut b, &["c2"], vec![], false);   // 2 code
    add(&mut b, &["t3"], vec![], false);   // 3 tests proves 2
    b.set_proves(1, 0).unwrap();
    b.set_proves(3, 2).unwrap();
    // The two agents overlap; each step asserts the order before starting it.
    assert_eq!(b.next(Agent::A), Order::Write(0));
    b.start(Agent::A, Order::Write(0)).unwrap();
    assert_eq!(b.next(Agent::B), Order::Write(1));
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    assert_eq!(b.next(Agent::B), Order::Write(2));
    b.start(Agent::B, Order::Write(2)).unwrap();
    b.written(0, vec![]).unwrap();
    assert_eq!(b.next(Agent::A), Order::Write(3));
    b.start(Agent::A, Order::Write(3)).unwrap();
    b.written(3, vec![]).unwrap();
    b.written(2, vec![]).unwrap();
    assert_eq!(b.next(Agent::B), Order::Review(0));
    b.start(Agent::B, Order::Review(0)).unwrap();
    b.reviewed(0, true).unwrap();
    assert_eq!(b.next(Agent::A), Order::Fix(0));
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    assert_eq!(b.line(Agent::A), &[0, 3, 0]);
    assert_eq!(b.line(Agent::B), &[1, 2]);
    // The deadlock: no single line has a start.
    assert_eq!(b.next_join(), None);
    // The two parts: A's [0, 3, 0] and B's [1, 2], A first (its first id is
    // lower). Every proving task has what it proves in the other part.
    assert_eq!(
        b.next_joins(),
        Some(vec![
            Join { agent: Agent::A, count: 3 },
            Join { agent: Agent::B, count: 2 },
        ])
    );
    let joins = b.next_joins().unwrap();
    b.joined_parts(&joins).unwrap();
    for id in 0..4 {
        assert_eq!(b.state(id), State::Joined, "task {id}");
    }
}

/// The line [tests, code] of one agent joins: A starts the code, B writes the
/// tests that prove it, A's session is dropped (the code goes back to Ready),
/// then B writes the code itself. B's line is [tests, code] and the tests join
/// with the code they prove, as one part of 2.
#[test]
fn the_tests_and_code_line_of_one_agent_joins() {
    let mut b = Board::new();
    add(&mut b, &["c0"], vec![], false);  // 0 code
    add(&mut b, &["t1"], vec![], false);  // 1 tests proves 0
    b.set_proves(1, 0).unwrap();
    // A starts the code; B then writes the tests, which prove an open code.
    assert_eq!(b.next(Agent::A), Order::Write(0));
    b.start(Agent::A, Order::Write(0)).unwrap();
    assert_eq!(b.next(Agent::B), Order::Write(1));
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    // A's session is dropped: the code it was writing goes back to Ready.
    b.dropped(Agent::A);
    assert_eq!(b.state(0), State::Ready);
    // B writes the code: B's line is [tests, code].
    assert_eq!(b.next(Agent::B), Order::Write(0));
    b.start(Agent::B, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    assert_eq!(b.line(Agent::B), &[1, 0]);
    // The tests and the code they prove join together, as one part of 2.
    assert_eq!(b.next_join(), Some(Join { agent: Agent::B, count: 2 }));
    b.joined(Join { agent: Agent::B, count: 2 }).unwrap();
    assert_eq!(b.state(0), State::Joined);
    assert_eq!(b.state(1), State::Joined);
}





// A second random run, this time with proves in it: reviews that find faults
// and joins that fail at most once per task. Every task ends Joined.
#[test]
fn ten_thousand_random_boards_with_proves_end_every_task_joined() {
    let mut rng = Rng::new(0x2026_1226);
    for run in 0..10_000 {
        let count = 1 + rng.below(14) as usize; // 1 to 14 tasks
        let mut board = Board::new();
        let mut task_files: Vec<Vec<String>> = Vec::new();
        // Decide the proves relations first: 30% of the tasks prove a lower id.
        let mut proves: Vec<Option<usize>> = vec![None; count];
        let mut proved = vec![false; count];
        for id in 1..count {
            if rng.chance(30) {
                let n = rng.below(id as u64) as usize;
                // No proves chains and one prover per task, the set Plan::parse
                // accepts: the task proved is not itself a prover and is not
                // proved already.
                if proves[n].is_none() && !proved[n] {
                    proves[id] = Some(n);
                    proved[n] = true;
                }
            }
        }
        for id in 0..count {
            // One or two files among the six, sharing none with the task this
            // one proves, as Plan::parse requires.
            let want = 1 + rng.below(2) as usize;
            let mut fs: Vec<String> = Vec::new();
            let avoid: Vec<String> = match proves[id] {
                Some(n) => task_files[n].clone(),
                None => Vec::new(),
            };
            while fs.len() < want {
                let f = format!("f{}", rng.below(6));
                if !fs.contains(&f) && !avoid.contains(&f) {
                    fs.push(f);
                }
            }
            // Needs among up to four ids before this one, never the task this
            // one proves, as Plan::parse requires.
            let mut needs: Vec<usize> = Vec::new();
            if id > 0 && rng.chance(40) {
                let lo = id.saturating_sub(4);
                let span = id - lo;
                // The proved task is not a need, so one fewer id is available
                // when it falls in the span.
                let skip = usize::from(proves[id].is_some_and(|n| n >= lo));
                let want = (1 + rng.below(2) as usize).min(span - skip);
                while needs.len() < want {
                    let c = lo + rng.below(span as u64) as usize;
                    if !needs.contains(&c) && proves[id] != Some(c) {
                        needs.push(c);
                    }
                }
            }
            board
                .add(&format!("task {id}"), fs.clone(), needs, true)
                .unwrap();
            task_files.push(fs);
        }
        for id in 0..count {
            if let Some(n) = proves[id] {
                board.set_proves(id, n).unwrap();
            }
        }
        // Drive the board: each agent takes one order at a time, then the joins
        // run. A join fails at most once per task, so no task reaches Stuck.
        let mut join_failed = vec![false; count];
        let mut steps = 0usize;
        while !(0..count).all(|id| board.state(id) == State::Joined) {
            steps += 1;
            assert!(steps < 1000, "run {run}: the board made no progress");
            for agent in [Agent::A, Agent::B] {
                match board.next(agent) {
                    Order::Write(id) => {
                        board.start(agent, Order::Write(id)).unwrap();
                        board.written(id, task_files[id].clone()).unwrap();
                    }
                    Order::Review(id) => {
                        board.start(agent, Order::Review(id)).unwrap();
                        board.reviewed(id, rng.chance(40)).unwrap();
                    }
                    Order::Fix(id) => {
                        board.start(agent, Order::Fix(id)).unwrap();
                        board.fixed(id).unwrap();
                    }
                    Order::Wait => {}
                }
            }
            if let Some(joins) = board.next_joins() {
                let ids: Vec<usize> = joins
                    .iter()
                    .flat_map(|j| board.line(j.agent)[..j.count].to_vec())
                    .collect();
                if ids.iter().all(|id| !join_failed[*id]) && rng.chance(20) {
                    let target = board.join_failed_parts(&joins).unwrap();
                    join_failed[target] = true;
                } else {
                    board.joined_parts(&joins).unwrap();
                }
            }
        }
        for id in 0..count {
            assert_eq!(
                board.state(id),
                State::Joined,
                "run {run}: task {id} did not join"
            );
        }
    }
}
