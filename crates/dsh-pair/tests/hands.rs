//! The hands on real git: small repos in temp folders, removed at the end.
//! One test per duty of the hands — the copies, the line on top of main,
//! the review, the join with its checks.

use dsh_pair::hands::{Check, Hands, Joined};
use dsh_pair::Agent;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// A temp folder, removed when the test ends.
struct Temp {
    root: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Temp {
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-hands-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Temp { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Runs git in `dir`; panics when it fails, and carries its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git {args:?} in {} failed: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A small repo on branch main with an initial commit, identity set.
fn repo(t: &Temp, name: &str) -> PathBuf {
    let dir = t.path(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    identity(&dir);
    write(&dir, "README.md", "# repo\n");
    add(&dir, "README.md");
    commit(&dir, "base");
    dir
}

/// The git identity every test repo needs.
fn identity(dir: &Path) {
    git(dir, &["config", "user.name", "tester"]);
    git(dir, &["config", "user.email", "tester@example.com"]);
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

fn add(dir: &Path, name: &str) {
    git(dir, &["add", name]);
}

/// Commits everything staged and returns the head sha.
fn commit(dir: &Path, msg: &str) -> String {
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"]).trim().to_string()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn open_twice_reuses_the_copies() {
    let t = Temp::new("open-twice");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    assert_eq!(hands.copy(Agent::A), home.join("a"));
    assert_eq!(hands.copy(Agent::B), home.join("b"));
    for name in ["a", "b", "join"] {
        let dir = home.join(name);
        assert!(dir.join(".git").exists(), "{name} was not cloned");
        assert_eq!(git(&dir, &["branch", "--show-current"]).trim(), "main");
        assert_eq!(
            git(&dir, &["remote", "get-url", "origin"]).trim(),
            main_repo.to_str().unwrap()
        );
    }
    // A commit in the copy survives the second open: it is reused, not
    // cloned again.
    write(&home.join("a"), "marker.txt", "x\n");
    add(&home.join("a"), "marker.txt");
    let before = commit(&home.join("a"), "marker");
    Hands::open(&main_repo, &home).unwrap();
    assert_eq!(
        git(&home.join("a"), &["rev-parse", "HEAD"]).trim(),
        before
    );
    // Err when the main repo is not on branch main.
    git(&main_repo, &["checkout", "-qb", "other"]);
    assert!(Hands::open(&main_repo, &home).is_err());
}

#[test]
fn update_drops_the_joined_commit_and_keeps_the_next_on_top_of_main() {
    let t = Temp::new("update-drops");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    write(&a, "f1", "1\n");
    add(&a, "f1");
    commit(&a, "task one");
    write(&a, "f2", "2\n");
    add(&a, "f2");
    commit(&a, "task two");
    write(&a, "f3", "3\n");
    add(&a, "f3");
    commit(&a, "task three");
    // The first commit of the line joins.
    let joined = hands
        .join(Agent::A, 1, 3, &[], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert!(main_repo.join("f1").exists());
    // Main moves with another commit.
    write(&main_repo, "m.txt", "m\n");
    add(&main_repo, "m.txt");
    commit(&main_repo, "main moves");
    // The line still carries the joined commit under the two open ones:
    // update with open 2 drops it and keeps the next on top of main.
    let start = hands.update(Agent::A, 2).unwrap();
    assert!(start.on_top);
    assert_eq!(start.commit, git(&a, &["rev-parse", "HEAD"]).trim());
    let origin_main = git(&a, &["rev-parse", "origin/main"])
        .trim()
        .to_string();
    assert_eq!(git(&a, &["rev-parse", "HEAD~2"]).trim(), origin_main);
    assert_eq!(
        git(&a, &["rev-list", "--count", "HEAD", "^origin/main"]).trim(),
        "2"
    );
    assert!(a.join("f1").exists());
    assert!(a.join("f2").exists());
    assert!(a.join("f3").exists());
}

#[test]
fn update_with_a_conflict_leaves_the_line_as_it_was() {
    let t = Temp::new("update-conflict");
    let main_repo = repo(&t, "main");
    write(&main_repo, "shared.txt", "base\n");
    add(&main_repo, "shared.txt");
    commit(&main_repo, "shared");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    let a = hands.copy(Agent::A);
    write(&a, "shared.txt", "A\n");
    add(&a, "shared.txt");
    let c_a = commit(&a, "agent A");
    // Main moves on the same line.
    write(&main_repo, "shared.txt", "M\n");
    add(&main_repo, "shared.txt");
    commit(&main_repo, "main moves");
    let start = hands.update(Agent::A, 1).unwrap();
    assert!(!start.on_top);
    assert_eq!(start.commit, c_a);
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert_eq!(
        git(&a, &["rev-list", "--count", "HEAD", "^origin/main"]).trim(),
        "1"
    );
    assert_eq!(read(&a.join("shared.txt")), "A\n");
    // The rebase is aborted: no rebase state is left behind.
    assert!(!a.join(".git").join("rebase-merge").exists());
    assert!(git(&a, &["status", "--porcelain"])
        .trim()
        .is_empty());
}

#[test]
fn work_counts_commits_names_files_and_lists_uncommitted_in_left() {
    let t = Temp::new("work");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let start = hands.update(Agent::A, 0).unwrap();
    assert!(start.on_top);
    // A write: modify README.md, add task.txt, in two commits.
    write(&a, "README.md", "# changed\n");
    add(&a, "README.md");
    commit(&a, "task one");
    write(&a, "task.txt", "t\n");
    add(&a, "task.txt");
    commit(&a, "task two");
    let work = hands.work(Agent::A, &start.commit).unwrap();
    assert_eq!(work.commits, 2);
    assert_eq!(work.files.len(), 2);
    assert!(work.files.contains(&"README.md".to_string()));
    assert!(work.files.contains(&"task.txt".to_string()));
    assert!(work.left.is_empty());
    // Uncommitted: modify task.txt, add a new file.
    write(&a, "task.txt", "t2\n");
    write(&a, "left.txt", "l\n");
    let work = hands.work(Agent::A, &start.commit).unwrap();
    assert_eq!(work.commits, 2);
    assert!(work.left.contains(&"task.txt".to_string()));
    assert!(work.left.contains(&"left.txt".to_string()));
    assert!(!work.left.contains(&"README.md".to_string()));
    // Err when start_commit is no longer an ancestor of the line.
    let b = hands.copy(Agent::B);
    write(&b, "b.txt", "b\n");
    add(&b, "b.txt");
    let c_b = commit(&b, "agent B");
    assert!(hands.work(Agent::A, &c_b).is_err());
}

#[test]
fn show_gives_the_commit_asked_for_and_only_its_diff() {
    let t = Temp::new("show");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B writes two commits on top of main.
    write(&b, "two.txt", "two\n");
    add(&b, "two.txt");
    let c_two = commit(&b, "task two");
    write(&b, "three.txt", "three\n");
    add(&b, "three.txt");
    commit(&b, "task three");
    // A reviews: back 1 gives the older commit, not the newest.
    let diff = hands.show(Agent::A, 1, 1).unwrap();
    assert!(diff.contains("two.txt"));
    assert!(diff.contains("+two"));
    assert!(!diff.contains("three"));
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_two);
    // back 0 gives the newest.
    let diff = hands.show(Agent::A, 0, 1).unwrap();
    assert!(diff.contains("three.txt"));
    assert!(!diff.contains("two.txt"));
    // Err when the reviewer's copy has uncommitted changes.
    write(&a, "README.md", "dirty\n");
    assert!(hands.show(Agent::A, 0, 1).is_err());
    // hide brings A back to its own branch main, the edit thrown away.
    hands.hide(Agent::A).unwrap();
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(read(&a.join("README.md")), "# repo\n");
}

#[test]
fn hide_brings_back_the_reviewers_own_line_and_removes_an_edit_and_a_new_file() {
    let t = Temp::new("hide");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // A has its own line: one commit of its own.
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    let c_a = commit(&a, "agent A");
    // B writes something for A to review.
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    commit(&b, "agent B");
    // A reviews B's newest commit: detached on it.
    hands.show(Agent::A, 0, 1).unwrap();
    assert_ne!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    // The reviewer changes things while detached.
    write(&a, "README.md", "edited\n");
    write(&a, "scratch.txt", "junk\n");
    hands.hide(Agent::A).unwrap();
    // Back on branch main, on A's own line; the edit and the new file gone.
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert_eq!(read(&a.join("README.md")), "# repo\n");
    assert!(!a.join("scratch.txt").exists());
    assert!(git(&a, &["status", "--porcelain"])
        .trim()
        .is_empty());
}

#[test]
fn join_reads_the_writers_branch_main_when_its_copy_is_detached() {
    let t = Temp::new("join-detached");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // A writes one commit; B writes two.
    write(&a, "a.txt", "A\n");
    add(&a, "a.txt");
    commit(&a, "agent A");
    write(&b, "b.txt", "B1\n");
    add(&b, "b.txt");
    commit(&b, "agent B one");
    write(&b, "c.txt", "C\n");
    add(&b, "c.txt");
    let c_b_two = commit(&b, "agent B two");
    // B's copy is detached on the other's commit.
    git(&b, &["fetch", a.to_str().unwrap(), "main"]);
    let c_a = git(&b, &["rev-parse", "FETCH_HEAD"])
        .trim()
        .to_string();
    git(&b, &["checkout", "--detach", &c_a]);
    assert_eq!(git(&b, &["rev-parse", "HEAD"]).trim(), c_a);
    // Join B's line: it is B's own commits that join, not A's.
    let joined = hands
        .join(Agent::B, 2, 2, &[], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert!(main_repo.join("b.txt").exists());
    assert!(main_repo.join("c.txt").exists());
    assert!(!main_repo.join("a.txt").exists());
    // B's branch main is where it was: the join read it, not HEAD.
    assert_eq!(git(&b, &["rev-parse", "main"]).trim(), c_b_two);
}

#[test]
fn a_fix_committed_after_a_second_task_joins_with_it() {
    let t = Temp::new("fix-after-second");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let b = hands.copy(Agent::B);
    // B writes task one, then task two on top of it.
    write(&b, "f1.txt", "one\n");
    add(&b, "f1.txt");
    commit(&b, "task one");
    write(&b, "f2.txt", "two\n");
    add(&b, "f2.txt");
    commit(&b, "task two");
    // The review finds a fault in task one; B fixes it after task two.
    write(&b, "f1.txt", "one fixed\n");
    add(&b, "f1.txt");
    commit(&b, "fix task one");
    // Joining all of them brings the fix too.
    let joined = hands
        .join(Agent::B, 3, 3, &[], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert_eq!(read(&main_repo.join("f1.txt")), "one fixed\n");
    assert_eq!(read(&main_repo.join("f2.txt")), "two\n");
}

#[test]
fn a_red_check_leaves_main_alone_and_the_tail_has_the_message() {
    let t = Temp::new("red-check");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    write(&a, "x.txt", "x\n");
    add(&a, "x.txt");
    commit(&a, "task one");
    let before = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo boom >&2; exit 1".into(),
        ],
    };
    let joined = hands
        .join(Agent::A, 1, 1, std::slice::from_ref(&check), Duration::from_secs(60))
        .unwrap();
    match joined {
        Joined::Red { check: got, tail } => {
            assert_eq!(got, check);
            assert!(tail.contains("boom"), "tail was: {tail}");
        }
        other => panic!("expected Red, got {other:?}"),
    }
    // Main does not move.
    assert_eq!(
        git(&main_repo, &["rev-parse", "HEAD"]).trim(),
        before
    );
    assert!(!main_repo.join("x.txt").exists());
    // The output went to the join log.
    assert!(read(&home.join("join.log")).contains("boom"));
}

#[test]
fn a_conflict_names_the_files_and_the_next_join_works() {
    let t = Temp::new("join-conflict");
    let main_repo = repo(&t, "main");
    write(&main_repo, "shared.txt", "base\n");
    add(&main_repo, "shared.txt");
    commit(&main_repo, "shared");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // Both write the same line.
    write(&a, "shared.txt", "A\n");
    add(&a, "shared.txt");
    commit(&a, "agent A");
    write(&b, "shared.txt", "B\n");
    add(&b, "shared.txt");
    commit(&b, "agent B");
    // A joins first.
    let joined = hands
        .join(Agent::A, 1, 1, &[], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert_eq!(read(&main_repo.join("shared.txt")), "A\n");
    let after_a = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // B joins: the same line conflicts.
    let joined = hands
        .join(Agent::B, 1, 1, &[], Duration::from_secs(60))
        .unwrap();
    match joined {
        Joined::Conflict(files) => assert_eq!(files, vec!["shared.txt".to_string()]),
        other => panic!("expected Conflict, got {other:?}"),
    }
    // Main does not move.
    assert_eq!(
        git(&main_repo, &["rev-parse", "HEAD"]).trim(),
        after_a
    );
    assert_eq!(read(&main_repo.join("shared.txt")), "A\n");
    // B fixes its commit to touch another file; the next join works.
    git(&b, &["reset", "--hard", "HEAD~1"]);
    write(&b, "fix.txt", "fixed\n");
    add(&b, "fix.txt");
    commit(&b, "agent B fixed");
    let joined = hands
        .join(Agent::B, 1, 1, &[], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert_eq!(read(&main_repo.join("fix.txt")), "fixed\n");
    assert_eq!(read(&main_repo.join("shared.txt")), "A\n");
}

#[test]
fn an_uncommitted_edit_in_the_main_repo_blocks_and_the_edit_stays() {
    let t = Temp::new("blocked-edit");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    write(&a, "x.txt", "x\n");
    add(&a, "x.txt");
    commit(&a, "task one");
    let before = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // An uncommitted edit in the main repo.
    write(&main_repo, "README.md", "edited\n");
    let joined = hands
        .join(Agent::A, 1, 1, &[], Duration::from_secs(60))
        .unwrap();
    match joined {
        Joined::Blocked(why) => assert!(why.contains("uncommitted"), "why was: {why}"),
        other => panic!("expected Blocked, got {other:?}"),
    }
    // Main does not move and the edit is still there.
    assert_eq!(
        git(&main_repo, &["rev-parse", "HEAD"]).trim(),
        before
    );
    assert_eq!(read(&main_repo.join("README.md")), "edited\n");
    assert!(git(&main_repo, &["status", "--porcelain"])
        .contains("README.md"));
}

#[test]
fn main_moving_during_the_checks_restarts_once_and_ends_done() {
    let t = Temp::new("main-moved");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    write(&a, "x.txt", "x\n");
    add(&a, "x.txt");
    commit(&a, "task one");
    // Main moves while the first run of the checks is going.
    let mover = main_repo.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        write(&mover, "m.txt", "m\n");
        add(&mover, "m.txt");
        commit(&mover, "main moves");
    });
    let check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), "sleep 1".into()],
    };
    let joined = hands
        .join(Agent::A, 1, 1, &[check], Duration::from_secs(60))
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    // Main has both changes.
    assert_eq!(read(&main_repo.join("x.txt")), "x\n");
    assert_eq!(read(&main_repo.join("m.txt")), "m\n");
}

#[test]
fn a_check_past_its_limit_is_red_and_its_child_is_gone() {
    let t = Temp::new("check-limit");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    write(&a, "x.txt", "x\n");
    add(&a, "x.txt");
    commit(&a, "task one");
    let before = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // The check sleeps far past the limit and leaves its child's pid.
    let pid_file = home.join("sleep.pid");
    let script = format!(
        "sleep 30 & echo $! > {}; wait",
        pid_file.display()
    );
    let check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), script],
    };
    let start = Instant::now();
    let joined = hands
        .join(Agent::A, 1, 1, &[check], Duration::from_secs(1))
        .unwrap();
    assert!(matches!(joined, Joined::Red { .. }));
    // The kill came at the limit, not after the sleep's 30 seconds.
    assert!(start.elapsed() < Duration::from_secs(10));
    // Main does not move.
    assert_eq!(
        git(&main_repo, &["rev-parse", "HEAD"]).trim(),
        before
    );
    // The child process is gone.
    let pid = read(&pid_file).trim().to_string();
    let mut gone = false;
    for _ in 0..30 {
        let stat = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid])
            .output()
            .unwrap();
        let stat = String::from_utf8_lossy(&stat.stdout)
            .trim()
            .to_string();
        // Gone from ps, or only a zombie left behind.
        if stat.is_empty() || stat.starts_with('Z') {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(gone, "the sleep process {pid} is still there");
}