//! The hands on real git: small repos in temp folders, removed at the end.
//! One test per duty of the hands — the copies, the line on top of main,
//! the review, the join with its checks.

use dsh_pair::hands::{Check, Hands, Joined, Part, checks_to_run};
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
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "dsh-pair-hands-{name}-{}-{nanos}",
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

/// Runs git in `dir` with `git -C <dir>`, the full path, never the cwd of
/// the test process; panics when it fails, and carries its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("cannot run git in {}: {e}", dir.display()));
    assert!(
        out.status.success(),
        "git -C {} {args:?} failed: {}",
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

/// Writes a file, making the folders it needs first.
fn write_in(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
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
    identity(&home.join("a"));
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
    let c_three = commit(&a, "task three");
    // The first commit of the line joins, counted at the tip of the line.
    let joined = hands
        .join(Agent::A, 1, 3, &c_three, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_three = commit(&b, "task three");
    // A reviews: back 1 gives the older commit, not the newest, counted
    // from the tip A counted.
    let diff = hands.show(Agent::A, &c_three, 1, 1).unwrap();
    assert!(diff.contains("two.txt"));
    assert!(diff.contains("+two"));
    assert!(!diff.contains("three"));
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_two);
    // back 0 gives the newest.
    let diff = hands.show(Agent::A, &c_three, 0, 1).unwrap();
    assert!(diff.contains("three.txt"));
    assert!(!diff.contains("two.txt"));
    // Err when the reviewer's copy has uncommitted changes.
    write(&a, "README.md", "dirty\n");
    assert!(hands.show(Agent::A, &c_three, 0, 1).is_err());
    // hide brings A back to its own branch main, the edit thrown away.
    hands.hide(Agent::A).unwrap();
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(read(&a.join("README.md")), "# repo\n");
}

#[test]
fn hide_brings_back_the_reviewers_own_line_and_removes_an_edit_and_a_new_file() {
    let t = Temp::new("hide");
    let main_repo = repo(&t, "main");
    // A tracked folder and an ignore rule, so the cases below have a folder
    // that exists and a file that stays by design.
    write_in(&main_repo, "sub/keep.txt", "keep\n");
    add(&main_repo, "sub/keep.txt");
    commit(&main_repo, "a folder of its own");
    write_in(&main_repo, ".gitignore", "target/\n");
    add(&main_repo, ".gitignore");
    commit(&main_repo, "ignore target");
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
    let c_b = commit(&b, "agent B");
    // A reviews B's newest commit: detached on it.
    hands.show(Agent::A, &c_b, 0, 1).unwrap();
    assert_ne!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    // The reviewer changes things while detached: an edit of a tracked
    // file, a new file beside tracked ones, a new file in a new folder,
    // a new file in the existing folder sub, and an ignored file.
    write(&a, "README.md", "edited\n");
    write(&a, "scratch.txt", "junk\n");
    write_in(&a, "newdir/junk.txt", "junk\n");
    write_in(&a, "sub/junk.txt", "junk\n");
    write_in(&a, "target/junk.o", "junk\n");
    hands.hide(Agent::A).unwrap();
    // Back on branch main, on A's own line; every file the reviewer left
    // is gone, the ignored one stays by design.
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert_eq!(read(&a.join("README.md")), "# repo\n");
    assert!(!a.join("scratch.txt").exists());
    assert!(!a.join("newdir").exists(), "newdir was left behind");
    assert_eq!(read(&a.join("sub/keep.txt")), "keep\n");
    assert!(!a.join("sub/junk.txt").exists());
    assert!(
        a.join("target/junk.o").exists(),
        "the ignored file was removed, it stays by design"
    );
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
    // Join B's line: it is B's own commits that join, not A's, counted
    // from the tip B's caller counted.
    let joined = hands
        .join(Agent::B, 2, 2, &c_b_two, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_fix = commit(&b, "fix task one");
    // Joining all of them brings the fix too.
    let joined = hands
        .join(Agent::B, 3, 3, &c_fix, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_one = commit(&a, "task one");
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
        paths: vec![],
    };
    let joined = hands
        .join(Agent::A, 1, 1, &c_one, std::slice::from_ref(&check), Duration::from_secs(60), &|_, _| {})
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

// A join runs only the checks the change needs: a change inside one check's
// paths runs that check, and none of the checks of the other paths.
#[test]
fn a_join_touching_one_program_runs_only_its_check() {
    let t = Temp::new("join-paths-one");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    let checks = vec![
        Check {
            dir: ".".into(),
            args: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo app check ran; exit 1".into(),
            ],
            paths: vec!["app/".into()],
        },
        Check {
            dir: ".".into(),
            args: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo pair check ran; exit 1".into(),
            ],
            paths: vec!["crates/dsh-pair/".into()],
        },
    ];
    // A writes a change inside app/.
    write_in(&a, "app/x.rs", "x\n");
    add(&a, "app/x.rs");
    let c_app = commit(&a, "app task");
    // The app check runs and fails; the pair check never runs.
    let joined = hands
        .join(
            Agent::A,
            1,
            1,
            &c_app,
            &checks,
            Duration::from_secs(60),
            &|_, _| {},
        )
        .unwrap();
    match joined {
        Joined::Red { tail, .. } => {
            assert!(tail.contains("app check ran"), "tail was: {tail}");
            assert!(!tail.contains("pair check ran"), "tail was: {tail}");
        }
        other => panic!("expected Red, got {other:?}"),
    }
    // Main does not move.
    assert!(!main_repo.join("app").exists());
    // The line goes back to base; A writes a change inside crates/dsh-pair/.
    git(&a, &["reset", "--hard", "HEAD~1"]);
    write_in(&a, "crates/dsh-pair/y.rs", "y\n");
    add(&a, "crates/dsh-pair/y.rs");
    let c_pair = commit(&a, "pair task");
    // The pair check runs and fails; the app check never runs.
    let joined = hands
        .join(
            Agent::A,
            1,
            1,
            &c_pair,
            &checks,
            Duration::from_secs(60),
            &|_, _| {},
        )
        .unwrap();
    match joined {
        Joined::Red { tail, .. } => {
            assert!(tail.contains("pair check ran"), "tail was: {tail}");
            assert!(!tail.contains("app check ran"), "tail was: {tail}");
        }
        other => panic!("expected Red, got {other:?}"),
    }
    assert!(!main_repo.join("crates").exists());
}

// A file outside every path runs every check, for safety: the first check,
// whose paths do not match, runs and passes; the second fails.
#[test]
fn a_file_outside_every_path_runs_all_the_checks() {
    let t = Temp::new("join-paths-outside");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    let checks = vec![
        Check {
            dir: ".".into(),
            args: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo app check ran; exit 0".into(),
            ],
            paths: vec!["app/".into()],
        },
        Check {
            dir: ".".into(),
            args: vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo pair check ran; exit 1".into(),
            ],
            paths: vec!["crates/dsh-pair/".into()],
        },
    ];
    // A writes a change outside every path.
    write_in(&a, "other/z.txt", "z\n");
    add(&a, "other/z.txt");
    let c_all = commit(&a, "outside task");
    let joined = hands
        .join(
            Agent::A,
            1,
            1,
            &c_all,
            &checks,
            Duration::from_secs(60),
            &|_, _| {},
        )
        .unwrap();
    match joined {
        Joined::Red { tail, .. } => {
            assert!(tail.contains("pair check ran"), "tail was: {tail}");
        }
        other => panic!("expected Red, got {other:?}"),
    }
    // The first check ran too: its output is in the join log.
    let log = read(&home.join("join.log"));
    assert!(
        log.contains("app check ran"),
        "the first check did not run: {log}"
    );
    assert!(!main_repo.join("other").exists());
}

// A `.md` notes file in the paths of no check runs no test; with a file of
// a check only that check runs; any other file outside every path runs all.
#[test]
fn notes_alone_run_no_test() {
    let checks = vec![
        Check {
            dir: ".".into(),
            args: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            paths: vec!["app/".into()],
        },
        Check {
            dir: ".".into(),
            args: vec!["/bin/sh".into(), "-c".into(), "true".into()],
            paths: vec!["crates/dsh-pair/".into()],
        },
    ];
    let changed = |fs: &[&str]| fs.iter().map(|f| f.to_string()).collect::<Vec<_>>();
    // "RESULTS.md" alone: in the paths of no check, but notes run no test.
    assert!(checks_to_run(&checks, &changed(&["RESULTS.md"])).is_empty());
    // A note with a file of the first check: only the first check runs.
    assert_eq!(
        checks_to_run(&checks, &changed(&["RESULTS.md", "app/x.rs"])),
        vec![0]
    );
    // Any other file outside every path runs every check, for safety.
    assert_eq!(
        checks_to_run(&checks, &changed(&["other.txt"])),
        vec![0, 1]
    );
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
    let c_a = commit(&a, "agent A");
    write(&b, "shared.txt", "B\n");
    add(&b, "shared.txt");
    let c_b = commit(&b, "agent B");
    // A joins first.
    let joined = hands
        .join(Agent::A, 1, 1, &c_a, &[], Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert_eq!(read(&main_repo.join("shared.txt")), "A\n");
    let after_a = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // B joins: the same line conflicts.
    let joined = hands
        .join(Agent::B, 1, 1, &c_b, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_fixed = commit(&b, "agent B fixed");
    let joined = hands
        .join(Agent::B, 1, 1, &c_fixed, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_one = commit(&a, "task one");
    let before = git(&main_repo, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    // An uncommitted edit in the main repo.
    write(&main_repo, "README.md", "edited\n");
    let joined = hands
        .join(Agent::A, 1, 1, &c_one, &[], Duration::from_secs(60), &|_, _| {})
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
    let c_one = commit(&a, "task one");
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
        paths: vec![],
    };
    let joined = hands
        .join(Agent::A, 1, 1, &c_one, &[check], Duration::from_secs(60), &|_, _| {})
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
    let c_one = commit(&a, "task one");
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
        paths: vec![],
    };
    let start = Instant::now();
    let joined = hands
        .join(Agent::A, 1, 1, &c_one, &[check], Duration::from_secs(1), &|_, _| {})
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

/// A check never inherits the terminal environment: a variable whose name
/// contains TOKEN never reaches it. Setting the variable in the test process
/// is unsafe in this edition and leaks into the other tests, so the test
/// runs in a child process that carries the variable.
#[test]
fn a_token_variable_never_reaches_a_check() {
    const NAME: &str = "a_token_variable_never_reaches_a_check";
    if std::env::var_os("DSH_PAIR_TOKEN_CHILD").is_none() {
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env("DSH_PAIR_TOKEN_CHILD", "1")
            .env("PAIR_TOKEN_SECRET", "leak")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "the child failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    // The child carries PAIR_TOKEN_SECRET: the check below fails when the
    // variable reaches it.
    let t = Temp::new("token-check");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    write(&a, "x.txt", "x\n");
    add(&a, "x.txt");
    let c_one = commit(&a, "task one");
    let check = Check {
        dir: ".".into(),
        args: vec![
            "/bin/sh".into(),
            "-c".into(),
            "test -z \"$PAIR_TOKEN_SECRET\"".into(),
        ],
        paths: vec![],
    };
    let joined = hands
        .join(Agent::A, 1, 1, &c_one, std::slice::from_ref(&check), Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(
        matches!(joined, Joined::Done),
        "the check saw the terminal environment: {joined:?}"
    );
    assert!(main_repo.join("x.txt").exists());
}
// Fault 1: join counted the commits from the end of the other copy's branch
// main, so a commit the writer made while the join ran reached main. The
// writer has t1, counted, and commits t2 without telling; the join with t1's
// hash brings t1 only. Before the fix the join brings t2 and this fails.
#[test]
fn join_takes_the_counted_tip_and_ignores_what_the_writer_committed_after() {
    let t = Temp::new("join-tip");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("join"));
    let a = hands.copy(Agent::A);
    // The writer has t1 and the caller counts it.
    write(&a, "t1.txt", "one\n");
    add(&a, "t1.txt");
    let c_t1 = commit(&a, "task one");
    // The writer commits t2 without telling the caller.
    write(&a, "t2.txt", "two\n");
    add(&a, "t2.txt");
    commit(&a, "task two");
    // The join counts from the tip it was given: only t1 joins.
    let joined = hands
        .join(Agent::A, 1, 1, &c_t1, &[], Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    assert!(main_repo.join("t1.txt").exists(), "t1 did not join");
    assert!(
        !main_repo.join("t2.txt").exists(),
        "t2 joined though the caller never counted it"
    );
}

// Fault 2: a commit whose change is already in main stopped the cherry-pick
// as empty and left the cherry-pick in progress, so every later join failed.
// Both joins are Done here, and so is the next one. Before the fix B's join
// is an Err and this fails.
#[test]
fn a_commit_already_in_main_joins_done_and_the_next_join_works() {
    let t = Temp::new("join-empty");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // Both agents make the same change.
    write(&a, "same.txt", "same\n");
    add(&a, "same.txt");
    let c_a = commit(&a, "same change");
    write(&b, "same.txt", "same\n");
    add(&b, "same.txt");
    let c_b = commit(&b, "same change");
    // A joins first: Done.
    let joined = hands
        .join(Agent::A, 1, 1, &c_a, &[], Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(matches!(joined, Joined::Done));
    // B joins: its change is already in main, the cherry-pick is empty.
    let joined = hands
        .join(Agent::B, 1, 1, &c_b, &[], Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(matches!(joined, Joined::Done), "B's join was {joined:?}");
    // The next join works too.
    write(&b, "next.txt", "next\n");
    add(&b, "next.txt");
    let c_next = commit(&b, "next task");
    let joined = hands
        .join(Agent::B, 1, 1, &c_next, &[], Duration::from_secs(60), &|_, _| {})
        .unwrap();
    assert!(matches!(joined, Joined::Done), "the next join was {joined:?}");
    assert!(main_repo.join("next.txt").exists());
    assert_eq!(read(&main_repo.join("same.txt")), "same\n");
}

// The pick of an early write: a commit whose change is already in the line
// does not stop the pick as empty (--allow-empty --keep-redundant-commits,
// the way join_parts does), and the commit after it lands on the copy.
#[test]
fn pick_early_keeps_a_commit_already_in_the_line_and_picks_the_next() {
    let t = Temp::new("pick-early-empty");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    // The early write's two commits on top of the copy's main: the first
    // with a change, the second with another.
    let start = git(&a, &["rev-parse", "HEAD"]).trim().to_string();
    write(&a, "same.txt", "same\n");
    add(&a, "same.txt");
    commit(&a, "same change");
    write(&a, "new.txt", "new\n");
    add(&a, "new.txt");
    let tip = commit(&a, "new change");
    // The change of the first commit reaches the line: the main repo makes
    // the same change, and the copy's main comes to it.
    write(&main_repo, "same.txt", "same\n");
    add(&main_repo, "same.txt");
    commit(&main_repo, "same change");
    let main_now = hands.fetch_main(Agent::A).unwrap();
    hands.reset(Agent::A, &main_now).unwrap();
    // The pick: the first commit is empty on top of the line, the second
    // applies — the pick is clean, and the second change is on the copy.
    let picked = hands.pick_early(Agent::A, &start, &tip).unwrap();
    assert_eq!(picked, None, "the pick was {picked:?}");
    assert_eq!(read(&a.join("new.txt")), "new\n");
    assert_eq!(read(&a.join("same.txt")), "same\n");
}

// Fault 2: a join is a list of parts, at most one part per line. Two parts
// pick their commits in order, run the checks once, and main takes all of it.
#[test]
fn a_join_of_two_parts_gives_main_both_lines() {
    let t = Temp::new("join-two-parts");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // Line A: two tasks.
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    commit(&a, "a one");
    write(&a, "a2.txt", "a2\n");
    add(&a, "a2.txt");
    let tip_a = commit(&a, "a two");
    // Line B: one task.
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    let tip_b = commit(&b, "b one");
    let joined = hands
        .join_parts(
            &[
                Part {
                    agent: Agent::A,
                    commits: 2,
                    open: 2,
                    tip: tip_a,
                },
                Part {
                    agent: Agent::B,
                    commits: 1,
                    open: 1,
                    tip: tip_b,
                },
            ],
            &[],
            Duration::from_secs(60),
            &|_, _| {},
        )
        .unwrap();
    assert!(matches!(joined, Joined::Done), "join was {joined:?}");
    for f in ["a1.txt", "a2.txt", "b1.txt"] {
        assert!(main_repo.join(f).exists(), "{f} did not join");
    }
}

// The same join with a failing check: main takes nothing.
#[test]
fn a_join_of_two_parts_with_a_failing_check_gives_main_nothing() {
    let t = Temp::new("join-two-parts-red");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    for name in ["a", "b", "join"] {
        identity(&home.join(name));
    }
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    let tip_a = commit(&a, "a one");
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    let tip_b = commit(&b, "b one");
    let check = Check {
        dir: ".".into(),
        args: vec!["/bin/sh".into(), "-c".into(), "exit 1".into()],
        paths: vec![],
    };
    let joined = hands
        .join_parts(
            &[
                Part {
                    agent: Agent::A,
                    commits: 1,
                    open: 1,
                    tip: tip_a,
                },
                Part {
                    agent: Agent::B,
                    commits: 1,
                    open: 1,
                    tip: tip_b,
                },
            ],
            std::slice::from_ref(&check),
            Duration::from_secs(60),
            &|_, _| {},
        )
        .unwrap();
    assert!(matches!(joined, Joined::Red { .. }), "join was {joined:?}");
    for f in ["a1.txt", "b1.txt"] {
        assert!(
            !main_repo.join(f).exists(),
            "{f} joined though the check failed"
        );
    }
}

// Fault 3: git ran the hooks found in a copy, so a hook an agent wrote ran
// outside its sandbox. With core.hooksPath=/dev/null the hook never runs.
// Before the fix the marker exists and this fails.
#[test]
fn a_post_checkout_hook_in_a_copy_does_not_run_on_hide() {
    use std::os::unix::fs::PermissionsExt;
    let t = Temp::new("hide-hooks");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    let a = hands.copy(Agent::A);
    // A is detached, as a review leaves it.
    git(&a, &["checkout", "-q", "--detach", "HEAD"]);
    // Then an agent writes a hook in its copy that marks a file outside
    // the copy when it runs.
    let marker = t.path("hook-ran");
    let hooks = a.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    std::fs::write(
        hooks.join("post-checkout"),
        format!("#!/bin/sh\necho ran > {}\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(
        hooks.join("post-checkout"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    // hide checks out main again: the hook must not run.
    hands.hide(Agent::A).unwrap();
    assert!(
        !marker.exists(),
        "the hook in the copy ran outside its sandbox"
    );
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
}

// Fault 4: a session that died left its copy half way through a commit and
// with a new file; reset puts the line back as it was before. Before the fix
// reset does not exist and this does not compile.
#[test]
fn reset_leaves_the_line_as_it_was_after_half_a_commit_and_a_new_file() {
    let t = Temp::new("reset");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    let a = hands.copy(Agent::A);
    // The line: one good commit.
    write(&a, "line.txt", "one\n");
    add(&a, "line.txt");
    let c_line = commit(&a, "task one");
    // Half a commit: README.md changed and staged, line.txt changed but not
    // staged, and a new file untracked.
    write(&a, "README.md", "# half\n");
    add(&a, "README.md");
    write(&a, "line.txt", "half\n");
    write(&a, "new.txt", "new\n");
    // reset leaves the line as it was before.
    hands.reset(Agent::A, &c_line).unwrap();
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_line);
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
    assert_eq!(read(&a.join("README.md")), "# repo\n");
    assert_eq!(read(&a.join("line.txt")), "one\n");
    assert!(!a.join("new.txt").exists());
}

// Fault 4, part two: work is Err when the copy is not on branch main.
// Before the fix work succeeds on a detached copy and this fails.
#[test]
fn work_is_err_when_the_copy_is_not_on_branch_main() {
    let t = Temp::new("work-branch");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    let a = hands.copy(Agent::A);
    let start = hands.update(Agent::A, 0).unwrap();
    git(&a, &["checkout", "-q", "--detach", "HEAD"]);
    assert!(hands.work(Agent::A, &start.commit).is_err());
    git(&a, &["checkout", "-q", "main"]);
    assert!(hands.work(Agent::A, &start.commit).is_ok());
}

// The early write: peek puts the other agent's right-now state in the
// waiting agent's copy; keep_early saves what the early write did and brings
// the copy back to main.

#[test]
fn peek_brings_the_commit_changed_deleted_new_and_binary_files_and_no_ignored_one() {
    let t = Temp::new("peek");
    let main_repo = repo(&t, "main");
    // A tracked file B changes and one B deletes, and an ignore rule.
    write(&main_repo, "edit.txt", "base\n");
    add(&main_repo, "edit.txt");
    write(&main_repo, "gone.txt", "gone\n");
    add(&main_repo, "gone.txt");
    write_in(&main_repo, ".gitignore", "target/\n");
    add(&main_repo, ".gitignore");
    commit(&main_repo, "the files of the test");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B commits a new file, then leaves uncommitted: a changed file, a
    // deleted one, a new one, a binary one and an ignored one.
    write(&b, "committed.txt", "committed\n");
    add(&b, "committed.txt");
    let c_commit = commit(&b, "the commit of B");
    write(&b, "edit.txt", "changed\n");
    std::fs::remove_file(b.join("gone.txt")).unwrap();
    write(&b, "new.txt", "new\n");
    let bin: Vec<u8> = vec![0u8, 1, 2, 255, 128];
    std::fs::write(b.join("bin.dat"), &bin).unwrap();
    write_in(&b, "target/junk.o", "junk\n");
    let b_status = git(&b, &["status", "--porcelain", "-uall"]);
    let b_head = git(&b, &["rev-parse", "HEAD"]).trim().to_string();
    // A peeks: the other's right-now state comes into A's copy.
    let start = hands.peek(Agent::A).unwrap().start;
    // A's copy is detached on B's HEAD, with the draft commit on top.
    assert_eq!(
        git(&a, &["rev-parse", "HEAD~1"]).trim(),
        c_commit,
        "the commit of B is there"
    );
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), start, "the start");
    let subjects = git(&a, &["log", "--format=%s", "HEAD~1..HEAD"]);
    assert!(
        subjects.contains("the draft of the other agent"),
        "draft subjects: {subjects}"
    );
    assert_eq!(read(&a.join("edit.txt")), "changed\n");
    assert!(!a.join("gone.txt").exists(), "the deleted file came");
    assert_eq!(read(&a.join("new.txt")), "new\n");
    assert_eq!(std::fs::read(a.join("bin.dat")).unwrap(), bin, "the binary file");
    assert!(
        !a.join("target/junk.o").exists(),
        "the ignored file came"
    );
    // The other copy is left alone: same status, HEAD and file contents.
    assert_eq!(git(&b, &["status", "--porcelain", "-uall"]), b_status);
    assert_eq!(git(&b, &["rev-parse", "HEAD"]).trim(), b_head);
    assert_eq!(read(&b.join("edit.txt")), "changed\n");
    assert!(!b.join("gone.txt").exists());
    assert_eq!(read(&b.join("new.txt")), "new\n");
    assert_eq!(std::fs::read(b.join("bin.dat")).unwrap(), bin);
}

#[test]
fn peek_with_nothing_uncommitted_makes_no_draft_commit() {
    let t = Temp::new("peek-clean");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B has committed everything: no draft commit.
    write(&b, "only.txt", "only\n");
    add(&b, "only.txt");
    let c_b = commit(&b, "all committed");
    let start = hands.peek(Agent::A).unwrap().start;
    assert_eq!(start, c_b, "the start is the other's HEAD");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_b);
    assert!(
        git(&a, &["branch", "--show-current"]).trim().is_empty(),
        "the copy is detached on the other's HEAD"
    );
    let subjects = git(&a, &["log", "--format=%s", "-3"]);
    assert!(
        !subjects.contains("the draft of the other agent"),
        "a draft commit was made: {subjects}"
    );
    // Err when the agent's own copy has uncommitted changes, as show does.
    write(&a, "README.md", "dirty\n");
    assert!(hands.peek(Agent::A).is_err());
    hands.hide(Agent::A).unwrap();
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
}

#[test]
fn peek_at_puts_the_kept_commit_of_the_other_copy_in_place_of_its_head_and_looks_at_no_uncommitted_file() {
    let t = Temp::new("peek-at");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B commits the early work under refs/early/5, out of its main, and
    // leaves its main checked out with an uncommitted file.
    write(&b, "base.txt", "early\n");
    add(&b, "base.txt");
    let c_early = commit(&b, "the early work");
    git(&b, &["update-ref", "refs/early/5", &c_early]);
    git(&b, &["reset", "--hard", "HEAD~1"]);
    write(&b, "base.txt", "dirty\n");
    let b_status = git(&b, &["status", "--porcelain", "-uall"]);
    let b_head = git(&b, &["rev-parse", "HEAD"]).trim().to_string();
    // A's copy is clean on main.
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
    // peek_at with the kept commit: the copy holds the content of the
    // commit, not the uncommitted file of the other copy.
    let peeked = hands.peek_at(Agent::A, &c_early).unwrap();
    assert_eq!(peeked.start, c_early, "the start is the kept commit");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_early, "the start");
    assert!(
        git(&a, &["branch", "--show-current"]).trim().is_empty(),
        "the copy is detached on the kept commit"
    );
    assert_eq!(read(&a.join("base.txt")), "early\n", "the content of the commit");
    let subjects = git(&a, &["log", "--format=%s", "-3"]);
    assert!(
        !subjects.contains("the draft of the other agent"),
        "a draft commit was made: {subjects}"
    );
    // The other copy is left alone: same status, HEAD and file contents.
    assert_eq!(git(&b, &["status", "--porcelain", "-uall"]), b_status);
    assert_eq!(git(&b, &["rev-parse", "HEAD"]).trim(), b_head);
    assert_eq!(read(&b.join("base.txt")), "dirty\n");
}

#[test]
fn keep_early_saves_the_commit_and_the_half_done_file_under_refs_early_and_returns_the_copy_to_main() {
    let t = Temp::new("keep");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // A has its own line on main, the commit the copy must come back to.
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    let c_a = commit(&a, "agent A");
    // B has something for A to peek.
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    commit(&b, "agent B");
    let peeked = hands.peek(Agent::A).unwrap();
    // The early write: a commit of its own and a half done file.
    write(&a, "early.txt", "early\n");
    add(&a, "early.txt");
    commit(&a, "the early write");
    write(&a, "half.txt", "half\n");
    let kept = hands.keep_early(Agent::A, 3, &peeked).unwrap();
    let kept = kept.expect("something was kept");
    assert_eq!(kept.start, peeked.start);
    assert_eq!(kept.commits, 2, "commits: {}", kept.commits);
    assert!(
        kept.files.contains(&"early.txt".to_string()),
        "files: {:?}",
        kept.files
    );
    assert!(kept.files.contains(&"half.txt".to_string()));
    // The ref holds the tip: the commit plus the half done file.
    assert_eq!(git(&a, &["rev-parse", "refs/early/3"]).trim(), kept.tip);
    let subjects = git(&a, &["log", "--format=%s", &format!("{}..refs/early/3", peeked.start)]);
    assert!(subjects.contains("the early write"), "ref subjects: {subjects}");
    assert!(subjects.contains("half done"), "ref subjects: {subjects}");
    assert_eq!(
        git(&a, &["show", "refs/early/3:half.txt"]).trim(),
        "half",
        "the half done file is in the ref"
    );
    // The copy is on main, clean, at the commit it had before.
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
}

// Gap a: a peek that fails once it has started to change the copy leaves
// the copy detached, and the agent's next write cannot run. The copy goes
// back to main, clean, and the error still goes out. Before the fix the
// copy stays detached on the other's HEAD and this fails.
#[test]
fn peek_error_after_the_checkout_returns_the_copy_to_main_clean() {
    use std::os::unix::fs::PermissionsExt;
    let t = Temp::new("peek-error");
    let main_repo = repo(&t, "main");
    write(&main_repo, "edit.txt", "base\n");
    add(&main_repo, "edit.txt");
    commit(&main_repo, "the file");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B has an uncommitted change it made unreadable: copying it into the
    // agent's copy fails after the checkout.
    write(&b, "edit.txt", "changed\n");
    let path = b.join("edit.txt");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    assert!(hands.peek(Agent::A).is_err(), "peek gives the error");
    // The copy is back on main, clean, so the next write can run.
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
    // The permission goes back so the temp folder can be removed.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
}

// Gap b: the early write can move branch main of its copy (git checkout main
// and a commit); that work would enter the line. keep_early brings main back
// to the commit it had before peek, whatever was done, and what was
// committed stays saved under refs/early/<id>. Before the fix main stays
// moved and this fails.
#[test]
fn keep_early_brings_main_back_when_the_early_write_moved_it() {
    let t = Temp::new("keep-main");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    let c_a = commit(&a, "agent A");
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    commit(&b, "agent B");
    let peeked = hands.peek(Agent::A).unwrap();
    assert_eq!(peeked.main, c_a, "main had this commit before peek");
    // The early write moves branch main of its copy and commits there.
    git(&a, &["checkout", "-q", "main"]);
    write(&a, "early.txt", "early\n");
    add(&a, "early.txt");
    let c_moved = commit(&a, "the moved main");
    let kept = hands.keep_early(Agent::A, 7, &peeked).unwrap();
    assert!(kept.is_some(), "the moved commit is kept");
    // main is back at the commit it had before peek, and HEAD is on it.
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(git(&a, &["rev-parse", "main"]).trim(), c_a);
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
    // What was committed is still saved under refs/early/<id>.
    assert_eq!(git(&a, &["rev-parse", "refs/early/7"]).trim(), c_moved);
}

// Gap c: peek reads the second letter of git status, so a file the other
// removed with git rm (a staged deletion) or renamed with git mv stays in
// the copy under its old name, and names with spaces, quotes or accents
// break the line reading. Before the fix the old names stay and this fails.
#[test]
fn peek_brings_git_rm_and_git_mv_and_names_with_spaces_and_accents() {
    let t = Temp::new("peek-rm-mv");
    let main_repo = repo(&t, "main");
    write(&main_repo, "rm.txt", "gone\n");
    add(&main_repo, "rm.txt");
    write(&main_repo, "old.txt", "moved\n");
    add(&main_repo, "old.txt");
    write(&main_repo, "café notes.txt", "base\n");
    add(&main_repo, "café notes.txt");
    commit(&main_repo, "the files");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    // B: a git rm, a git mv to a name with a space, and an edit of the
    // accented name.
    git(&b, &["rm", "-q", "rm.txt"]);
    git(&b, &["mv", "old.txt", "new mv.txt"]);
    write(&b, "café notes.txt", "changed\n");
    hands.peek(Agent::A).unwrap();
    assert!(!a.join("rm.txt").exists(), "the git rm file stayed");
    assert!(!a.join("old.txt").exists(), "the git mv old name stayed");
    assert_eq!(read(&a.join("new mv.txt")), "moved\n");
    assert_eq!(read(&a.join("café notes.txt")), "changed\n");
}

#[test]
fn keep_early_with_no_change_returns_none_and_returns_the_copy_to_main() {
    let t = Temp::new("keep-none");
    let main_repo = repo(&t, "main");
    let home = t.path("home");
    let hands = Hands::open(&main_repo, &home).unwrap();
    identity(&home.join("a"));
    identity(&home.join("b"));
    let a = hands.copy(Agent::A);
    let b = hands.copy(Agent::B);
    write(&a, "a1.txt", "a1\n");
    add(&a, "a1.txt");
    let c_a = commit(&a, "agent A");
    write(&b, "b1.txt", "b1\n");
    add(&b, "b1.txt");
    commit(&b, "agent B");
    let start = hands.peek(Agent::A).unwrap();
    // No work was done: None, and the copy is back on main.
    let kept = hands.keep_early(Agent::A, 0, &start).unwrap();
    assert!(kept.is_none(), "nothing was kept: {kept:?}");
    assert_eq!(git(&a, &["branch", "--show-current"]).trim(), "main");
    assert_eq!(git(&a, &["rev-parse", "HEAD"]).trim(), c_a);
    assert!(git(&a, &["status", "--porcelain"]).trim().is_empty());
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&a)
        .args(["rev-parse", "--verify", "refs/early/0"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "a ref was saved for nothing");
}
