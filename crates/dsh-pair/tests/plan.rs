//! The plan tests: what `Plan::parse` accepts and rejects, the defaults,
//! the board a plan makes, the measure, a whole plan driven through the
//! board until every task is Joined, and the proves faults, the proves
//! briefs and a whole proving plan driven by one agent alone.

use dsh_pair::plan::Plan;
use dsh_pair::{Agent, Order, State};

// Two independent tasks of 5 minutes each.
const GOOD: &str = r#"{"goal": "ship the board", "tasks": [
  {"title": "parse", "request": "read the plan", "files": ["src/a.rs"], "minutes": 5},
  {"title": "check", "request": "check the plan", "files": ["src/b.rs"], "minutes": 5}
]}"#;

#[test]
fn a_good_plan_parses_and_the_board_gives_the_two_agents_different_tasks() {
    let plan = Plan::parse(GOOD).unwrap();
    assert_eq!(plan.goal, "ship the board");
    assert_eq!(plan.tasks.len(), 2);
    let mut b = plan.board().unwrap();
    // At the start A takes task 0; once A is writing it, B takes task 1,
    // so the two agents work on different tasks from the start.
    let first = b.next(Agent::A);
    assert_eq!(first, Order::Write(0));
    b.start(Agent::A, first).unwrap();
    assert_eq!(b.next(Agent::B), Order::Write(1));
}

#[test]
fn a_plan_with_several_faults_returns_all_of_them() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "", "request": "", "files": [], "needs": [5], "minutes": 0, "gives": "g"},
      {"title": "t", "request": "r", "files": ["", "/abs.rs", "a/../b.rs", "x.rs", "x.rs"], "needs": [0, 0, 7], "minutes": -1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(
        faults,
        vec![
            "task 0: empty title",
            "task 0: empty request",
            "task 0: no files",
            "task 0: need 5 is not a lower id",
            "task 0: minutes 0 must be finite and above 0",
            "task 1: file 0 is empty",
            "task 1: file 1 is absolute",
            "task 1: file 2 has a .. part",
            "task 1: file 4 appears twice",
            "task 1: need 0 appears twice",
            "task 1: need 7 is not a lower id",
            "task 1: minutes -1 must be finite and above 0",
        ]
    );
}

#[test]
fn broken_json_is_one_fault_with_the_parser_message() {
    let faults = Plan::parse("not json").unwrap_err();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert!(faults[0].contains("line 1"), "{}", faults[0]);
}

#[test]
fn needs_and_review_take_their_defaults() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t", "request": "r", "files": ["a.rs"], "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    assert!(plan.tasks[0].needs.is_empty());
    assert!(!plan.tasks[0].review);
}

#[test]
fn an_unknown_field_is_a_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t", "request": "r", "files": ["a.rs"], "minutes": 1, "extra": 3}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert!(faults[0].contains("extra"), "{}", faults[0]);
    // Also at the plan level.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t", "request": "r", "files": ["a.rs"], "minutes": 1}
    ], "extra": 3}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert!(faults[0].contains("extra"), "{}", faults[0]);
}

#[test]
fn four_tasks_of_five_minutes_with_no_ties_give_best_two() {
    let tasks: Vec<String> = (0..4)
        .map(|i| {
            format!(
                r#"{{"title": "t{i}", "request": "r", "files": ["f{i}.rs"], "minutes": 5}}"#
            )
        })
        .collect();
    let text = format!(r#"{{"goal": "g", "tasks": [{}]}}"#, tasks.join(", "));
    let plan = Plan::parse(&text).unwrap();
    let m = plan.measure();
    assert_eq!(m.total, 20.0);
    assert_eq!(m.longest, 5.0);
    assert_eq!(m.chain, vec![0]);
    // 20 / max(5, 20/2) = 20 / 10 = 2.0
    assert_eq!(m.best, 2.0);
    assert!(m.hubs.is_empty());
}

#[test]
fn four_tasks_of_five_minutes_on_one_file_give_longest_twenty_and_best_one() {
    let tasks: Vec<String> = (0..4)
        .map(|_| r#"{"title": "t", "request": "r", "files": ["same.rs"], "minutes": 5}"#.to_string())
        .collect();
    let text = format!(r#"{{"goal": "g", "tasks": [{}]}}"#, tasks.join(", "));
    let plan = Plan::parse(&text).unwrap();
    let m = plan.measure();
    // All four share the file, so one chain holds them all: 4 x 5 = 20.
    assert_eq!(m.total, 20.0);
    assert_eq!(m.longest, 20.0);
    assert_eq!(m.chain, vec![0, 1, 2, 3]);
    // 20 / max(20, 20/2) = 20 / 20 = 1.0
    assert_eq!(m.best, 1.0);
}

#[test]
fn a_mixed_plan_gives_the_longest_chain() {
    // Worked out by hand:
    //   0: a.rs,        3 min
    //   1: b.rs,        4 min
    //   2: a.rs, c.rs,  2 min  waits for 0 (shares a.rs)
    //   3: d.rs,        5 min
    //   4: needs 2,     1 min
    // Chains: 0->2->4 = 3+2+1 = 6; 1 = 4; 3 = 5. Longest is 6 on [0, 2, 4].
    // total = 3+4+2+5+1 = 15; best = 15 / max(6, 15/2) = 15 / 7.5 = 2.0.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 3},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 4},
      {"title": "t2", "request": "r", "files": ["a.rs", "c.rs"], "minutes": 2, "gives": "g"},
      {"title": "t3", "request": "r", "files": ["d.rs"], "minutes": 5},
      {"title": "t4", "request": "r", "files": ["e.rs"], "needs": [2], "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    let m = plan.measure();
    assert_eq!(m.total, 15.0);
    assert_eq!(m.longest, 6.0);
    assert_eq!(m.chain, vec![0, 2, 4]);
    assert_eq!(m.best, 2.0);
}

#[test]
fn hubs_come_most_first_then_by_name() {
    // c.rs is touched by 0, 1, 2, 3 (4 tasks); a.rs by 0, 1, 2 (3);
    // b.rs by 0, 1, 3 (3). The two of 3 come in name order.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["c.rs", "a.rs", "b.rs"], "minutes": 1},
      {"title": "t1", "request": "r", "files": ["c.rs", "a.rs", "b.rs"], "minutes": 1},
      {"title": "t2", "request": "r", "files": ["c.rs", "a.rs"], "minutes": 1},
      {"title": "t3", "request": "r", "files": ["c.rs", "b.rs"], "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    let m = plan.measure();
    assert_eq!(
        m.hubs,
        vec![
            ("c.rs".to_string(), 4),
            ("a.rs".to_string(), 3),
            ("b.rs".to_string(), 3),
        ]
    );
}

#[test]
fn a_whole_plan_driven_through_the_board_ends_with_every_task_joined() {
    // 0 and 1 on their own files; 2 needs 0. None reviewed (the default).
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "g"},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 1},
      {"title": "t2", "request": "r", "files": ["c.rs"], "needs": [0], "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    let mut b = plan.board().unwrap();
    let mut rounds = 0;
    loop {
        rounds += 1;
        assert!(rounds < 50, "the drive does not end");
        // Each agent takes its order: write, review (no faults) or fix.
        let mut acted = false;
        for agent in [Agent::A, Agent::B] {
            match b.next(agent) {
                Order::Write(id) => {
                    b.start(agent, Order::Write(id)).unwrap();
                    b.written(id, vec![]).unwrap();
                    acted = true;
                }
                Order::Review(id) => {
                    b.start(agent, Order::Review(id)).unwrap();
                    b.reviewed(id, false).unwrap();
                    acted = true;
                }
                Order::Fix(id) => {
                    b.start(agent, Order::Fix(id)).unwrap();
                    b.fixed(id).unwrap();
                    acted = true;
                }
                Order::Wait => {}
            }
        }
        // When nobody can act, join what is joinable.
        if !acted {
            match b.next_join() {
                Some(join) => b.joined(join).unwrap(),
                None => break,
            }
        }
    }
    assert_eq!(b.len(), 3);
    for id in 0..b.len() {
        assert_eq!(b.state(id), State::Joined, "task {id} is not Joined");
    }
}

#[test]
fn a_file_that_is_not_plain_relative_is_a_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t", "request": "r", "files": ["./src/a.rs", "src//b.rs", "src/c.rs/", "src\\d.rs"], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(
        faults,
        vec![
            "task 0: file 0 \"./src/a.rs\" must be written \"src/a.rs\"",
            "task 0: file 1 \"src//b.rs\" must be written \"src/b.rs\"",
            "task 0: file 2 \"src/c.rs/\" must be written \"src/c.rs\"",
            "task 0: file 3 \"src\\d.rs\" is not plain relative",
        ]
    );
}

#[test]
fn two_tasks_that_write_the_same_file_in_two_ways_never_pass_parse() {
    // One task on "src/a.rs", another on "./src/a.rs": the second is a fault.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "a", "request": "r", "files": ["src/a.rs"], "minutes": 1},
      {"title": "b", "request": "r", "files": ["./src/a.rs"], "minutes": 1}
    ]}"#;
    assert!(Plan::parse(text).is_err());
    // In the same file list they also keep the appears twice fault.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "a", "request": "r", "files": ["src/a.rs", "./src/a.rs"], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(
        faults,
        vec![
            "task 0: file 1 \"./src/a.rs\" must be written \"src/a.rs\"",
            "task 0: file 1 appears twice",
        ]
    );
}

#[test]
fn a_needed_task_that_says_nothing_about_what_it_gives_is_a_fault() {
    // One task that needs it.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"title": "t1", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(
        faults,
        vec!["task 0: tasks 1 need it but it does not say what it gives"]
    );
    // Two tasks that need it, once, naming both.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "  "},
      {"title": "t1", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1},
      {"title": "t2", "request": "r", "files": ["c.rs"], "needs": [0], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(
        faults,
        vec!["task 0: tasks 1, 2 need it but it does not say what it gives"]
    );
    // None when the needed task says what it gives.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "t1", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1}
    ]}"#;
    assert!(Plan::parse(text).is_ok());
    // A need that is not a lower id already has its fault and does not count.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"title": "t1", "request": "r", "files": ["b.rs"], "needs": [1], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(faults, vec!["task 1: need 1 is not a lower id"]);
}

#[test]
fn brief_is_the_text_the_agent_gets() {
    let text = r#"{"goal": "ship", "tasks": [
      {"title": "parse", "request": "read it", "files": ["src/a.rs"], "minutes": 1, "gives": "fn parse() -> Plan"},
      {"title": "check", "request": "check it", "files": ["src/b.rs"], "minutes": 1, "gives": "fn check() -> bool"},
      {"title": "join", "request": "join them", "files": ["src/c.rs"], "needs": [0, 1], "minutes": 1, "gives": "fn join()"},
      {"title": "solo", "request": "do it", "files": ["src/d.rs"], "minutes": 1},
      {"title": "seed", "request": "make it", "files": ["src/e.rs"], "minutes": 1, "gives": "fn seed() -> Seed\nfn seed_all() -> Vec<Seed>"},
      {"title": "plant", "request": "plant it", "files": ["src/f.rs"], "needs": [4], "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    // A task with two needs and a gives.
    assert_eq!(
        plan.brief(2),
        r#"GOAL OF THE WHOLE PLAN
ship

YOUR TASK: join
join them

YOUR FILES
- src/c.rs
Change only these files. Another agent may be changing the others right now.

ALREADY DONE BY OTHER TASKS
Use these names and signatures exactly as written:
- parse: fn parse() -> Plan
- check: fn check() -> bool

YOU MUST LEAVE
fn join()
Other tasks are written against these names and signatures. Leave them exactly as written."#
    );
    // A task with no needs and no gives: the parts with nothing to say are
    // left out.
    assert_eq!(
        plan.brief(3),
        r#"GOAL OF THE WHOLE PLAN
ship

YOUR TASK: solo
do it

YOUR FILES
- src/d.rs
Change only these files. Another agent may be changing the others right now."#
    );
    // A needed task whose gives has two lines: the line after the first is
    // indented two spaces.
    assert_eq!(
        plan.brief(5),
        r#"GOAL OF THE WHOLE PLAN
ship

YOUR TASK: plant
plant it

YOUR FILES
- src/f.rs
Change only these files. Another agent may be changing the others right now.

ALREADY DONE BY OTHER TASKS
Use these names and signatures exactly as written:
- seed: fn seed() -> Seed
  fn seed_all() -> Vec<Seed>"#
    );
}

#[test]
fn every_prove_fault_is_found() {
    // proves is not a lower id.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 1, "proves": 1}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 1: proves 1 is not a lower id"]
    );
    // proves is also in needs.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "t1", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1, "proves": 0}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 1: proves 0 is also in needs"]
    );
    // the proved task itself proves another.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 1, "gives": "fn b()", "proves": 0},
      {"title": "t2", "request": "r", "files": ["c.rs"], "minutes": 1, "proves": 1}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 2: task 1 proves another task"]
    );
    // the two share a file.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "t1", "request": "r", "files": ["a.rs"], "minutes": 1, "proves": 0}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 1: shares file a.rs with task 0"]
    );
    // the proved task has empty gives.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 1, "proves": 0}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 0: tasks 1 prove it but it does not say what it gives"]
    );
    // A plan that proves a task with gives and no other fault parses.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "sign", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "code", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1, "gives": "fn b()"},
      {"title": "tests", "request": "r", "files": ["t.rs"], "proves": 1, "minutes": 1}
    ]}"#;
    assert!(Plan::parse(text).is_ok());
}

// Fault 4: two tasks that prove the same task are a fault.
#[test]
fn two_tasks_that_prove_the_same_task_are_a_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "t0", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "t1", "request": "r", "files": ["b.rs"], "minutes": 1, "proves": 0},
      {"title": "t2", "request": "r", "files": ["c.rs"], "minutes": 1, "proves": 0}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 0: tasks 1, 2 prove it, only one may"]
    );
}

#[test]
fn one_agent_alone_still_finishes_a_plan_with_a_proving_task() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "sign", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "fn a()", "review": false},
      {"title": "code", "request": "r", "files": ["b.rs"], "needs": [0], "minutes": 1, "gives": "fn b()", "review": false},
      {"title": "tests", "request": "r", "files": ["t.rs"], "proves": 1, "minutes": 1, "review": false}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    let mut b = plan.board().unwrap();
    let mut rounds = 0;
    loop {
        rounds += 1;
        assert!(rounds < 50, "the drive does not end");
        // Only A acts: B never comes. A wrote the code of task 1 and has
        // nothing else to write, so the proving task 2 falls back to A.
        let mut acted = false;
        match b.next(Agent::A) {
            Order::Write(id) => {
                b.start(Agent::A, Order::Write(id)).unwrap();
                b.written(id, vec![]).unwrap();
                acted = true;
            }
            Order::Review(id) => {
                b.start(Agent::A, Order::Review(id)).unwrap();
                b.reviewed(id, false).unwrap();
                acted = true;
            }
            Order::Fix(id) => {
                b.start(Agent::A, Order::Fix(id)).unwrap();
                b.fixed(id).unwrap();
                acted = true;
            }
            Order::Wait => {}
        }
        if !acted {
            match b.next_join() {
                Some(join) => b.joined(join).unwrap(),
                None => break,
            }
        }
    }
    assert_eq!(b.len(), 3);
    for id in 0..b.len() {
        assert_eq!(b.state(id), State::Joined, "task {id} is not Joined");
    }
}

#[test]
fn the_two_briefs_carry_their_new_proves_parts() {
    let text = r#"{"goal": "ship", "tasks": [
      {"title": "sign", "request": "make the signatures", "files": ["src/sig.rs"], "minutes": 1, "gives": "fn a() -> u32"},
      {"title": "code", "request": "write the bodies", "files": ["src/code.rs"], "needs": [0], "minutes": 1, "gives": "fn b() -> u32"},
      {"title": "tests", "request": "write the tests", "files": ["tests/code.rs"], "proves": 1, "minutes": 1}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    // The proving task: the code of task 1 is written now from the same
    // signatures, with its title, request and gives, and the rules of the
    // tests.
    let proving = plan.brief(2);
    assert!(proving.contains("ANOTHER AGENT WRITES THE CODE"), "{proving}");
    assert!(
        proving.contains("Another agent is writing the code of task 1 right now, from the same signatures."),
        "{proving}"
    );
    assert!(proving.contains("Task 1: code"), "{proving}");
    assert!(proving.contains("write the bodies"), "{proving}");
    assert!(proving.contains("The signatures it leaves:\nfn b() -> u32"), "{proving}");
    assert!(
        proving.contains("they must compile and check what its request promises, not how it works inside"),
        "{proving}"
    );
    assert!(
        proving.contains("While the functions of task 1 are still empty in this folder, do not run these tests, even if your task says to run them: check only that they compile, with the same cargo test command plus --no-run. The program runs them when the code and the tests are joined. If the code of task 1 is already in this folder, run them."),
        "{proving}"
    );
    assert!(proving.contains("Never write the code of task 1."), "{proving}");
    // The proved task: which test file is written now, and to leave it
    // alone.
    let proved = plan.brief(1);
    assert!(proved.contains("THE TESTS OF THIS TASK"), "{proved}");
    assert!(
        proved.contains("Another agent is writing the tests of this task right now, in tests/code.rs."),
        "{proved}"
    );
    assert!(
        proved.contains("Leave tests/code.rs alone: do not write or change them."),
        "{proved}"
    );
    // A task that proves nothing and is proved by nothing keeps the brief
    // of today.
    let plain = plan.brief(0);
    assert!(!plain.contains("ANOTHER AGENT WRITES THE CODE"), "{plain}");
    assert!(!plain.contains("THE TESTS OF THIS TASK"), "{plain}");
}

// The proving task writes the tests from the signatures alone, in a copy
// without what the proved task needs: when the proved task needs a task
// that shares a file with it, the proving task needs that task too.
#[test]
fn a_proving_task_needs_the_task_that_leaves_a_file_of_the_proved_one() {
    // One missing need: the tests prove the code, the code needs the sign
    // task, and the sign task leaves src/x.rs, which the code writes too.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "sign", "request": "r", "files": ["src/x.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "code", "request": "r", "files": ["src/x.rs", "src/y.rs"], "needs": [0], "minutes": 1, "gives": "fn b()"},
      {"title": "tests", "request": "r", "files": ["tests/x.rs"], "proves": 1, "minutes": 1}
    ]}"#;
    assert_eq!(
        Plan::parse(text).unwrap_err(),
        vec!["task 2: proves 1 but does not need task 0, which leaves the files of 1"]
    );
    // The same plan with the need in the tests task is right: signatures,
    // code and tests.
    let text = r#"{"goal": "g", "tasks": [
      {"title": "sign", "request": "r", "files": ["src/x.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "code", "request": "r", "files": ["src/x.rs", "src/y.rs"], "needs": [0], "minutes": 1, "gives": "fn b()"},
      {"title": "tests", "request": "r", "files": ["tests/x.rs"], "needs": [0], "proves": 1, "minutes": 1}
    ]}"#;
    assert!(Plan::parse(text).is_ok());
}

// A proved task that needs only a task with no file in common gives no fault.
#[test]
fn a_proved_task_that_needs_only_a_task_with_no_file_in_common_is_no_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"title": "sign", "request": "r", "files": ["src/x.rs"], "minutes": 1, "gives": "fn a()"},
      {"title": "code", "request": "r", "files": ["src/y.rs"], "needs": [0], "minutes": 1, "gives": "fn b()"},
      {"title": "tests", "request": "r", "files": ["tests/x.rs"], "proves": 1, "minutes": 1}
    ]}"#;
    assert!(Plan::parse(text).is_ok());
}

// The real failure: a planner that numbers its tasks from 1. The ids 1 to 4
// are accepted and every need and prove drops by 1.
#[test]
fn a_plan_numbered_from_one_drops_one_from_every_need_and_prove() {
    let text = r#"{"goal": "g", "tasks": [
      {"id": 1, "title": "t1", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "g1"},
      {"id": 2, "title": "t2", "request": "r", "files": ["b.rs"], "minutes": 1, "needs": [1], "gives": "g2"},
      {"id": 3, "title": "t3", "request": "r", "files": ["c.rs"], "minutes": 1, "needs": [1], "gives": "g3"},
      {"id": 4, "title": "t4", "request": "r", "files": ["d.rs"], "minutes": 1, "needs": [2], "proves": 3}
    ]}"#;
    let plan = Plan::parse(text).unwrap();
    assert_eq!(plan.tasks[0].needs, Vec::<usize>::new());
    assert_eq!(plan.tasks[1].needs, vec![0]);
    assert_eq!(plan.tasks[2].needs, vec![0]);
    assert_eq!(plan.tasks[3].needs, vec![1]);
    assert_eq!(plan.tasks[3].proves, Some(2));
}

#[test]
fn ids_from_zero_give_the_same_plan_as_no_ids() {
    let with_ids = r#"{"goal": "g", "tasks": [
      {"id": 0, "title": "t", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "g"},
      {"id": 1, "title": "u", "request": "r", "files": ["b.rs"], "minutes": 1, "needs": [0]}
    ]}"#;
    let without_ids = r#"{"goal": "g", "tasks": [
      {"title": "t", "request": "r", "files": ["a.rs"], "minutes": 1, "gives": "g"},
      {"title": "u", "request": "r", "files": ["b.rs"], "minutes": 1, "needs": [0]}
    ]}"#;
    assert_eq!(
        Plan::parse(with_ids).unwrap(),
        Plan::parse(without_ids).unwrap()
    );
}

#[test]
fn ids_from_one_with_a_need_of_zero_is_one_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"id": 1, "title": "t", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"id": 2, "title": "u", "request": "r", "files": ["b.rs"], "minutes": 1, "needs": [0]}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(faults, vec!["the ids start at 1 but a task points to 0"]);
}

#[test]
fn ids_out_of_order_are_one_fault() {
    let text = r#"{"goal": "g", "tasks": [
      {"id": 0, "title": "t", "request": "r", "files": ["a.rs"], "minutes": 1},
      {"id": 2, "title": "u", "request": "r", "files": ["b.rs"], "minutes": 1},
      {"id": 1, "title": "v", "request": "r", "files": ["c.rs"], "minutes": 1}
    ]}"#;
    let faults = Plan::parse(text).unwrap_err();
    assert_eq!(faults, vec!["write the ids 0, 1, 2... in list order, one per task"]);
}