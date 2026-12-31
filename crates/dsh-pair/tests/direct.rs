//! The direct plan tests: the form of a divided request — CONTRACT, NEEDS,
//! REVIEW and READ — the plan `direct::plan` builds from it, and the board
//! the plan drives, reviewed only when a task asks for it.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use dsh_pair::direct::plan;
use dsh_pair::{Agent, Order, State};

/// A temporary repo folder with a `sub` folder inside, unique per test,
/// removed when the test ends.
struct TempRepo(PathBuf);

impl TempRepo {
    fn new(name: &str) -> TempRepo {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-tests-direct-{name}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        TempRepo(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// "the contract reaches every task": the CONTRACT text goes before the
/// text of every task, and a task another task needs says what it gives —
/// the CONTRACT text when there is one.
#[test]
fn the_contract_reaches_every_task() {
    let t = TempRepo::new("contract");
    let request = "Ship the lamp.\n\n\
CONTRACT\n\
fn pair(a: u32) -> u32\n\n\
TASK 1: one\n\
FILES: a.txt\n\
Write a.\n\n\
TASK 2: two\n\
FILES: b.txt\n\
NEEDS: 1\n\
Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    // The goal is the introduction, the lines before the CONTRACT.
    assert_eq!(p.goal, "Ship the lamp.");
    for task in &p.tasks {
        assert!(
            task.request.starts_with("fn pair(a: u32) -> u32"),
            "the contract is not first in the request: {}",
            task.request
        );
    }
    assert!(p.tasks[0].request.contains("Write a."));
    assert!(p.tasks[1].request.contains("Write b."));
    // The needed task says what it gives: the CONTRACT text.
    assert_eq!(p.tasks[0].gives, "fn pair(a: u32) -> u32");
    assert!(p.tasks[1].gives.is_empty());
}

/// "NEEDS becomes the right ids and a wrong number is an error": the NEEDS
/// numbers count from the form's 1 and the plan counts from 0; the two
/// optional lines come in any order; a number that is not an earlier task
/// is an Err with its reason.
#[test]
fn needs_become_the_right_ids_and_a_wrong_number_is_an_err() {
    let t = TempRepo::new("needs");
    let request = "TASK 1: one\n\
FILES: a.txt\n\
Write a.\n\n\
TASK 2: two\n\
FILES: b.txt\n\
NEEDS: 1\n\
Write b.\n\n\
TASK 3: three\n\
FILES: c.txt\n\
REVIEW: yes\n\
NEEDS: 1, 2\n\
Write c.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert!(p.tasks[0].needs.is_empty());
    assert_eq!(p.tasks[1].needs, vec![0]);
    // REVIEW: yes before NEEDS still counts.
    assert_eq!(p.tasks[2].needs, vec![0, 1]);
    assert!(p.tasks[2].review);
    // Without a contract a needed task says what it gives: its title.
    assert_eq!(p.tasks[0].gives, "one");
    assert_eq!(p.tasks[1].gives, "two");
    assert!(p.tasks[2].gives.is_empty());
    // A number that is not an earlier task: 3 in TASK 2, and 0 anywhere.
    let later = "TASK 1: one\nFILES: a.txt\nWrite a.\n\n\
                 TASK 2: two\nFILES: b.txt\nNEEDS: 3\nWrite b.";
    let err = plan(later, t.path()).unwrap_err();
    assert!(err.contains("earlier"), "the reason does not name it: {err}");
    let zero = "TASK 1: one\nFILES: a.txt\nWrite a.\n\n\
                TASK 2: two\nFILES: b.txt\nNEEDS: 0\nWrite b.";
    let err = plan(zero, t.path()).unwrap_err();
    assert!(err.contains("earlier"), "the reason does not name it: {err}");
}

/// "two tasks that share a file make a direct plan": they are pieces of
/// one module, and the board keeps them in order.
#[test]
fn two_tasks_that_share_a_file_make_a_direct_plan() {
    let t = TempRepo::new("shared");
    let request = "TASK 1: one\n\
FILES: a.txt\n\
Write a.\n\n\
TASK 2: two\n\
FILES: a.txt, b.txt\n\
NEEDS: 1\n\
Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert_eq!(p.tasks.len(), 2);
    assert_eq!(p.tasks[1].needs, vec![0]);
    // The board keeps the pieces of one module in order.
    let mut b = p.board().unwrap();
    // While task 0 is Ready, task 1 waits for the file order.
    let first = b.next(Agent::A);
    assert_eq!(first, Order::Write(0));
    b.start(Agent::A, first).unwrap();
    // The open tie is by A, so B waits.
    assert_eq!(b.next(Agent::B), Order::Wait);
    b.written(0, vec![]).unwrap();
    // A goes on with the other piece of the module.
    assert_eq!(b.next(Agent::A), Order::Write(1));
    let join = b.next_join().expect("a join");
    assert_eq!(join.count, 1);
    b.joined(join).unwrap();
    // With task 0 joined, task 1 is free for B.
    assert_eq!(b.next(Agent::B), Order::Write(1));
}

/// "a task without REVIEW is not reviewed and goes from its write to its
/// join": written takes it to ToJoin, the other agent takes the other task,
/// and the join takes it.
#[test]
fn a_task_without_review_goes_from_its_write_to_its_join() {
    let t = TempRepo::new("no-review");
    let request = "TASK 1: one\n\
FILES: a.txt\n\
Write a.\n\n\
TASK 2: two\n\
FILES: b.txt\n\
Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert!(!p.tasks[0].review);
    assert!(!p.tasks[1].review);
    let mut b = p.board().unwrap();
    let first = b.next(Agent::A);
    assert_eq!(first, Order::Write(0));
    b.start(Agent::A, first).unwrap();
    b.written(0, vec![]).unwrap();
    assert_eq!(b.state(0), State::ToJoin);
    // The other agent takes the other task, not a review.
    assert_eq!(b.next(Agent::B), Order::Write(1));
    // The task joins without a review.
    let join = b.next_join().expect("a join");
    assert_eq!(join.count, 1);
    b.joined(join).unwrap();
    assert_eq!(b.state(0), State::Joined);
}

/// "with REVIEW: yes it is reviewed": written takes it to ToReview and the
/// other agent reviews it; after the review with no faults it is ToJoin.
#[test]
fn a_task_with_review_yes_is_reviewed() {
    let t = TempRepo::new("review-yes");
    let request = "TASK 1: one\n\
FILES: a.txt\n\
REVIEW: yes\n\
Write a.\n\n\
TASK 2: two\n\
FILES: b.txt\n\
Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert!(p.tasks[0].review);
    assert!(!p.tasks[1].review);
    let mut b = p.board().unwrap();
    let first = b.next(Agent::A);
    assert_eq!(first, Order::Write(0));
    b.start(Agent::A, first).unwrap();
    b.written(0, vec![]).unwrap();
    assert_eq!(b.state(0), State::ToReview);
    // The agent that did not write it reviews it.
    let order = b.next(Agent::B);
    assert_eq!(order, Order::Review(0));
    b.start(Agent::B, order).unwrap();
    b.reviewed(0, false).unwrap();
    assert_eq!(b.state(0), State::ToJoin);
}

/// "a READ line puts its function in the request of its task and not in the
/// other task": the task with the READ line carries the code of the item
/// under "CODE YOU NEED", the other task carries none of it.
#[test]
fn a_read_line_puts_the_function_in_its_task_only() {
    let t = TempRepo::new("read-line");
    std::fs::write(
        t.path().join("sub/mod.rs"),
        "fn alpha() -> u32 {\n    1\n}\n\nfn beta() -> u32 {\n    2\n}\n",
    )
    .unwrap();
    let request = "TASK 1: one\n\
 FILES: a.txt\n\
 READ: sub/mod.rs#alpha\n\
 Write a.\n\n\
 TASK 2: two\n\
 FILES: b.txt\n\
 Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert!(
        p.tasks[0].request.contains("fn alpha"),
        "the read code is not in the request of its task: {}",
        p.tasks[0].request
    );
    assert!(
        p.tasks[0].request.contains("CODE YOU NEED"),
        "the block header is not in the request of its task: {}",
        p.tasks[0].request
    );
    assert!(
        !p.tasks[1].request.contains("fn alpha"),
        "the read code leaked into the other task: {}",
        p.tasks[1].request
    );
    assert!(
        !p.tasks[1].request.contains("CODE YOU NEED"),
        "the block header leaked into the other task: {}",
        p.tasks[1].request
    );
}

/// "a card says who uses its code": after the code of a READ item, when a
/// second file uses the name and is not in the FILES of the task, the
/// request carries the "Also used in" line; a used file inside the FILES
/// does not appear.
#[test]
fn a_card_says_who_uses_its_code() {
    let t = TempRepo::new("also-used-in");
    let g = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(t.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    g(&["init"]);
    g(&["config", "user.name", "t"]);
    g(&["config", "user.email", "t@t"]);
    std::fs::write(
        t.path().join("sub/mod.rs"),
        "pub fn alpha() -> u32 {\n    1\n}\n",
    )
    .unwrap();
    std::fs::write(
        t.path().join("sub/other.rs"),
        "pub fn call() -> u32 {\n    alpha()\n}\n",
    )
    .unwrap();
    g(&["add", "sub/mod.rs", "sub/other.rs"]);
    g(&["commit", "-m", "one"]);
    let request = "TASK 1: one\n\
 FILES: a.txt\n\
 READ: sub/mod.rs#alpha\n\
 Write a.\n\n\
 TASK 2: two\n\
 FILES: b.txt\n\
 Write b.";
    let p = plan(request, t.path()).unwrap().expect("no plan");
    assert!(
        p.tasks[0].request.contains(
            "Also used in: sub/other.rs. If your change breaks one of them on \
             purpose, make the smallest edit there too, unless STATES says \
             that the other agent has it."
        ),
        "the card does not say who uses the code: {}",
        p.tasks[0].request
    );
    // The other task carries none of it.
    assert!(!p.tasks[1].request.contains("Also used in"));
    // A used file inside the FILES of the task is not named.
    let inside = "TASK 1: one\n\
 FILES: a.txt, sub/other.rs\n\
 READ: sub/mod.rs#alpha\n\
 Write a.\n\n\
 TASK 2: two\n\
 FILES: b.txt\n\
 Write b.";
    let p = plan(inside, t.path()).unwrap().expect("no plan");
    assert!(
        !p.tasks[0].request.contains("Also used in"),
        "a file of the task is named: {}",
        p.tasks[0].request
    );
}