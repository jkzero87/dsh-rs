//! One short test per rule of the board: the five orders of `next`, the two
//! blocking conditions, the Stuck and busy restrictions, and the error
//! semantics of each call. The multi-agent scenarios live in boards.rs.

use dsh_pair::{Agent, Board, BoardError, Join, Order, State};

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn add(b: &mut Board, f: &[&str], needs: Vec<usize>, review: bool) -> usize {
    b.add("task", files(f), needs, review).unwrap()
}

// Drive task `id` (ToJoin, just written by `writer`, alone on a joinable
// line) to Stuck: fail its join, let its writer fix it, fail its join again.
fn make_stuck(b: &mut Board, id: usize, writer: Agent) {
    let first = b.next_join().expect("the written task is joinable");
    b.join_failed(first).unwrap();
    b.start(writer, Order::Fix(id)).expect("the writer fixes its task");
    b.fixed(id).unwrap();
    let second = b.next_join().expect("the fixed task is joinable again");
    b.join_failed(second).unwrap();
}

// Drive an already-added, reviewed task from Ready to ToFix: A writes it, B
// reviews it and finds faults.
fn to_to_fix(b: &mut Board, id: usize) {
    b.start(Agent::A, Order::Write(id)).unwrap();
    b.written(id, vec![]).unwrap();
    b.start(Agent::B, Order::Review(id)).unwrap();
    b.reviewed(id, true).unwrap();
}

#[test]
fn rule_one_fix_is_a_task_this_agent_wrote_that_is_to_fix() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true);
    to_to_fix(&mut b, 0);
    assert_eq!(b.state(0), State::ToFix);
    assert_eq!(b.next(Agent::A), Order::Fix(0));
    // B did not write it, so B has no fix here.
    assert_eq!(b.next(Agent::B), Order::Wait);
}

#[test]
fn rule_two_review_is_a_task_the_other_agent_wrote_that_is_to_review() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true);
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    assert_eq!(b.state(0), State::ToReview);
    assert_eq!(b.next(Agent::B), Order::Review(0));
    // A wrote it, so A does not review it.
    assert_eq!(b.next(Agent::A), Order::Wait);
}

#[test]
fn rule_three_write_goes_to_a_task_tied_to_open_tasks_of_this_agent() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["a.rs"], vec![], false); // 1, shares the file with 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 is ToJoin: open, written by A
    // 1 is tied to the open 0, which A wrote: rule 3 gives it to A.
    assert_eq!(b.next(Agent::A), Order::Write(1));
    // For B the open tie is by A, so neither rule 3 nor rule 4 applies.
    assert_eq!(b.next(Agent::B), Order::Wait);
}

#[test]
fn rule_four_write_goes_to_a_task_tied_to_no_open_task() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["b.rs"], vec![], false); // 1, no tie to 0
    // Nothing is open: rule 4 applies, lowest id first.
    assert_eq!(b.next(Agent::A), Order::Write(0));
    assert_eq!(b.next(Agent::B), Order::Write(0));
}

#[test]
fn rule_five_wait_is_what_is_left() {
    let b = Board::new();
    assert_eq!(b.next(Agent::A), Order::Wait);
    assert_eq!(b.next(Agent::B), Order::Wait);
}

#[test]
fn a_ready_task_is_skipped_when_a_need_is_ready() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, the need, still Ready
    add(&mut b, &["b.rs"], vec![0], false); // 1 needs 0
    // 1 is skipped because its need 0 is Ready; only 0 is writable.
    assert_eq!(b.next(Agent::A), Order::Write(0));
}

#[test]
fn a_ready_task_is_skipped_when_a_need_is_stuck() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, the need
    add(&mut b, &["b.rs"], vec![0], false); // 1 needs 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToJoin on A's line
    make_stuck(&mut b, 0, Agent::A);
    assert_eq!(b.state(0), State::Stuck);
    // 1 is skipped because its need 0 is Stuck; nothing else is writable.
    assert_eq!(b.next(Agent::B), Order::Wait);
}

#[test]
fn a_ready_task_is_skipped_when_an_older_ready_task_shares_its_file() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, Ready, shares the file
    add(&mut b, &["a.rs"], vec![], false); // 1, skipped: older 0 is Ready
    // Only 0 keeps its place; 1 waits for the file order.
    assert_eq!(b.next(Agent::A), Order::Write(0));
}

#[test]
fn the_writer_of_a_stuck_task_gets_only_review_or_wait() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, A writes it, it goes Stuck
    add(&mut b, &["b.rs"], vec![], true); // 1, B writes it, A reviews it
    add(&mut b, &["c.rs"], vec![], false); // 2, a write A must not take
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // 0 ToJoin on A's line
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap(); // 1 ToReview on B's line
    make_stuck(&mut b, 0, Agent::A);
    assert_eq!(b.state(0), State::Stuck);
    // A wrote the Stuck task, so A gets only Review or Wait: the review of
    // task 1, not the write of task 2.
    assert_eq!(b.next(Agent::A), Order::Review(1));
}

#[test]
fn an_agent_that_is_writing_reviewing_or_fixing_gets_wait() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    add(&mut b, &["b.rs"], vec![], true); // 1
    b.start(Agent::A, Order::Write(0)).unwrap();
    assert_eq!(b.next(Agent::A), Order::Wait); // writing
    b.written(0, vec![]).unwrap();
    b.start(Agent::B, Order::Review(0)).unwrap();
    assert_eq!(b.next(Agent::B), Order::Wait); // reviewing
    b.reviewed(0, true).unwrap();
    b.start(Agent::A, Order::Fix(0)).unwrap();
    assert_eq!(b.next(Agent::A), Order::Wait); // fixing
}

#[test]
fn next_always_gives_the_lowest_id_that_applies() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["b.rs"], vec![], false); // 1
    add(&mut b, &["c.rs"], vec![], false); // 2
    // All three are writable by rule 4; the lowest id wins.
    assert_eq!(b.next(Agent::A), Order::Write(0));
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    // Now 1 and 2 are both ready and untied; 1 is the lowest.
    assert_eq!(b.next(Agent::B), Order::Write(1));
}

#[test]
fn modules_count_from_zero_in_the_order_of_their_first_task() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["b.rs"], vec![], false); // 1
    assert_eq!(b.module(1), 1); // two modules so far, by their first task
    add(&mut b, &["a.rs", "b.rs"], vec![], false); // 2, ties 0 and 1
    add(&mut b, &["c.rs"], vec![], false); // 3
    // 0 and 1 are one module through 2: it takes the number of its first
    // task, 0; the module of 3, whose first task is 3, is module 1.
    assert_eq!(b.module(0), 0);
    assert_eq!(b.module(1), 0);
    assert_eq!(b.module(2), 0);
    assert_eq!(b.module(3), 1);
    // The files written adds later do not change the modules: 0 touches
    // b.rs too, which would tie it to 1, but the modules stay.
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, files(&["b.rs"])).unwrap();
    assert_eq!(b.module(0), 0);
    assert_eq!(b.module(1), 0);
}

#[test]
fn add_rejects_a_need_that_is_not_lower() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    // The new id would be 1: a need of 1 is not lower, a need of 0 is.
    assert_eq!(
        b.add("later", files(&["b.rs"]), vec![1], true),
        Err(BoardError::Need(1))
    );
    assert_eq!(b.add("lower", files(&["c.rs"]), vec![0], true).unwrap(), 1);
    assert_eq!(b.len(), 2);
}

#[test]
fn start_changes_nothing_unless_next_gives_that_order() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    add(&mut b, &["b.rs"], vec![], true); // 1
    // next(A) is Write(0); asking for Write(1) must fail and change nothing.
    let err = b.start(Agent::A, Order::Write(1)).unwrap_err();
    assert_eq!(err, BoardError::State { id: 1, state: State::Ready });
    assert_eq!(b.state(1), State::Ready);
    assert_eq!(b.writer(1), None);
    // Wait carries no task.
    assert_eq!(b.start(Agent::A, Order::Wait), Err(BoardError::Wait));
}

#[test]
fn written_adds_the_touched_files_the_line_and_the_next_state() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0, review true
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, files(&["extra.rs", "a.rs"])).unwrap();
    assert_eq!(b.task(0).files, files(&["a.rs", "extra.rs"]));
    assert_eq!(b.line(Agent::A), &[0]);
    assert_eq!(b.state(0), State::ToReview);
    // A task with review false goes straight to ToJoin.
    add(&mut b, &["b.rs"], vec![], false); // 1
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    assert_eq!(b.state(1), State::ToJoin);
    assert_eq!(b.line(Agent::A), &[0, 1]);
}

#[test]
fn reviewed_sends_the_task_to_fix_or_to_join() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    add(&mut b, &["b.rs"], vec![], true); // 1
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    b.start(Agent::B, Order::Review(0)).unwrap();
    b.reviewed(0, false).unwrap();
    assert_eq!(b.state(0), State::ToJoin); // no fault: ToJoin
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    b.start(Agent::B, Order::Review(1)).unwrap();
    b.reviewed(1, true).unwrap();
    assert_eq!(b.state(1), State::ToFix); // fault: ToFix
}

#[test]
fn fixed_appends_the_id_again_and_sends_it_to_join() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0
    to_to_fix(&mut b, 0);
    assert_eq!(b.line(Agent::A), &[0]);
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    // The id is added again at the end of the writer's line.
    assert_eq!(b.line(Agent::A), &[0, 0]);
    assert_eq!(b.state(0), State::ToJoin);
}

#[test]
fn next_join_takes_the_longest_start_and_the_lower_first_id() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, A writes it
    add(&mut b, &["b.rs"], vec![], false); // 1, B writes it
    add(&mut b, &["c.rs"], vec![], false); // 2, A writes it
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    b.start(Agent::A, Order::Write(2)).unwrap();
    b.written(2, vec![]).unwrap();
    // Line A is [0, 2], line B is [1]; A's first id is lower.
    assert_eq!(b.line(Agent::A), &[0, 2]);
    assert_eq!(b.line(Agent::B), &[1]);
    assert_eq!(b.next_join(), Some(Join { agent: Agent::A, count: 2 }));
}

#[test]
fn next_join_stops_before_a_task_that_is_not_to_join() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0, ToJoin
    add(&mut b, &["b.rs"], vec![], true); // 1, ToReview
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    b.start(Agent::A, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    // Line A is [0, 1]; the start stops at 0 because 1 is not ToJoin.
    assert_eq!(b.line(Agent::A), &[0, 1]);
    assert_eq!(b.next_join(), Some(Join { agent: Agent::A, count: 1 }));
}

#[test]
fn next_join_is_none_when_no_start_is_to_join() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0, review true
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // ToReview, not ToJoin
    assert_eq!(b.next_join(), None);
}

#[test]
fn joined_makes_the_tasks_joined_and_leaves_the_line() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    add(&mut b, &["b.rs"], vec![], false); // 1
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    b.start(Agent::B, Order::Write(1)).unwrap();
    b.written(1, vec![]).unwrap();
    let join = b.next_join().unwrap(); // A's line [0], first id lower
    b.joined(join).unwrap();
    assert_eq!(b.state(0), State::Joined);
    assert_eq!(b.state(1), State::ToJoin);
    assert_eq!(b.line(Agent::A), Vec::<usize>::new());
    assert_eq!(b.line(Agent::B), &[1]);
}

#[test]
fn join_failed_sends_the_last_task_to_fix_then_to_stuck() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap(); // ToJoin on A's line
    let first = b.next_join().unwrap();
    b.join_failed(first).unwrap();
    assert_eq!(b.state(0), State::ToFix);
    // Fix it, then fail the join again: now it is Stuck.
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    let second = b.next_join().unwrap();
    b.join_failed(second).unwrap();
    assert_eq!(b.state(0), State::Stuck);
}

#[test]
fn resolved_is_the_same_as_fixed() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], false); // 0
    b.start(Agent::A, Order::Write(0)).unwrap();
    b.written(0, vec![]).unwrap();
    let first = b.next_join().unwrap();
    b.join_failed(first).unwrap();
    b.start(Agent::A, Order::Fix(0)).unwrap();
    b.fixed(0).unwrap();
    let second = b.next_join().unwrap();
    b.join_failed(second).unwrap();
    assert_eq!(b.state(0), State::Stuck);
    b.resolved(0).unwrap();
    assert_eq!(b.state(0), State::ToJoin);
    assert_eq!(b.line(Agent::A), &[0, 0, 0]);
}

#[test]
fn a_call_that_does_not_fit_returns_the_id_and_the_state() {
    let mut b = Board::new();
    add(&mut b, &["a.rs"], vec![], true); // 0, Ready
    // written needs Writing.
    assert_eq!(
        b.written(0, vec![]),
        Err(BoardError::State { id: 0, state: State::Ready })
    );
    // reviewed needs Reviewing.
    assert_eq!(
        b.reviewed(0, false),
        Err(BoardError::State { id: 0, state: State::Ready })
    );
    // fixed needs Fixing.
    assert_eq!(
        b.fixed(0),
        Err(BoardError::State { id: 0, state: State::Ready })
    );
    // resolved needs Stuck.
    assert_eq!(
        b.resolved(0),
        Err(BoardError::State { id: 0, state: State::Ready })
    );
}