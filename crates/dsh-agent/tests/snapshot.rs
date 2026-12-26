//! Tests for the per-turn file-change snapshots (`src/snapshot.rs`, piece
//! 11): the private git dir, the snapshot/diff cycle, the limits, and the
//! guarantees the serve layer relies on — the project's own `.git` is never
//! read for config or written, a timeout leaves no stale `index.lock`, and
//! the turn after a timeout works.
//!
//! Every test builds its folders under `CARGO_TARGET_TMPDIR` and its own
//! snapshot root, so tests never touch the real
//! `~/.local/share/dsh-rs/snapshots` and never run in parallel over one
//! git dir. They need `git` on the PATH and nothing else — no model.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dsh_agent::snapshot::{
    Changes, FileStatus, Snapshotter, MAX_DIFF_LINES, MAX_FILES, MAX_TOTAL_BYTES,
};

/// A temp folder that removes itself when the test ends, even on failure.
struct TempFolder(PathBuf);

impl TempFolder {
    fn new(path: PathBuf) -> Self {
        TempFolder(path)
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempFolder {
    type Target = PathBuf;
    fn deref(&self) -> &PathBuf {
        &self.0
    }
}

impl AsRef<Path> for TempFolder {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<std::ffi::OsStr> for TempFolder {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

impl std::fmt::Debug for TempFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

/// The nanoseconds of the clock: they keep the folder name unique across
/// runs, so an old leftover never collides with a fresh test.
fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

/// A test folder under the target tmpdir, freshly created.
fn folder(name: &str) -> TempFolder {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("snapshot-{name}-{}", nanos()));
    fs::create_dir_all(&dir).expect("test folder");
    TempFolder::new(dir.canonicalize().expect("real path"))
}

/// A snapshotter with its own root under the target tmpdir (never the real
/// home snapshots) and the production time limit. The root goes away when
/// the test ends, also when it fails.
fn snapshotter(name: &str) -> (Snapshotter, TempFolder) {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("snapshot-root-{name}-{}", nanos()));
    (
        Snapshotter::new(root.clone(), Duration::from_secs(2)),
        TempFolder::new(root),
    )
}

/// `git` must be on the PATH for every test here; without it they cannot
/// run (the task: the live snapshot tests need git only, not the model).
fn require_git() {
    let ok = Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(ok, "git is required to run the snapshot tests");
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn run(folder: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(folder)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git spawn");
    assert!(status.status.success(), "git {args:?} failed");
}

/// A fingerprint of every file under `dir`: the sorted (relative path,
/// content length, content bytes) list. Used to prove the project's `.git`
/// is byte-identical before and after a snapshot.
fn fingerprint(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        let mut names: Vec<_> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        for path in names {
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else {
                out.push((
                    path.strip_prefix(dir).unwrap().display().to_string(),
                    fs::read(&path).unwrap_or_default(),
                ));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn edited_new_deleted_renamed_and_binary_files() {
    require_git();
    let dir = folder("statuses");
    let (snap, _root) = snapshotter("statuses");

    write(&dir.join("keep.txt"), "one\ntwo\nthree\n");
    write(&dir.join("drop.txt"), "bye\n");
    write(&dir.join("sub/move.txt"), "content\n");
    write(&dir.join("bin.png"), "\u{0}\u{1}\u{2}not really a png\u{3}");

    let start = snap.snapshot(&dir).expect("start snapshot");
    assert!(!start.tree.is_empty());

    // Edit, add, delete, rename, binary.
    write(&dir.join("keep.txt"), "one\nTWO\nthree\nfour\n");
    write(&dir.join("added.txt"), "new file\n");
    fs::remove_file(dir.join("drop.txt")).unwrap();
    fs::rename(dir.join("sub/move.txt"), dir.join("sub/moved.txt")).unwrap();
    write(&dir.join("bin2.png"), "\u{0}\u{4}another binary\u{5}");

    let end = snap.snapshot(&dir).expect("end snapshot");
    assert_ne!(start.tree, end.tree);

    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert!(!changes.is_empty());

    let find = |p: &str| changes.files.iter().find(|f| f.path == p);

    let keep = find("keep.txt").cloned().expect("keep.txt");
    assert_eq!(keep.status, FileStatus::Modified);
    assert_eq!((keep.added, keep.removed), (2, 1));
    assert!(keep.diff.contains("+TWO"));
    assert!(keep.diff.contains("-two"));

    let added = find("added.txt").cloned().expect("added.txt");
    assert_eq!(added.status, FileStatus::Added);
    assert_eq!(added.added, 1);
    assert_eq!(added.removed, 0);

    let dropped = find("drop.txt").cloned().expect("drop.txt");
    assert_eq!(dropped.status, FileStatus::Deleted);
    assert_eq!(dropped.removed, 1);

    let moved = find("sub/moved.txt").cloned().expect("sub/moved.txt");
    assert_eq!(moved.status, FileStatus::Renamed);
    assert_eq!(moved.old_path.as_deref(), Some("sub/move.txt"));

    let bin = find("bin2.png").cloned().expect("bin2.png");
    assert!(bin.binary, "the binary file must be marked");
    assert_eq!((bin.added, bin.removed), (0, 0));
    assert!(bin.diff.is_empty(), "a binary file carries no diff lines");

    // Totals match the per-file counts.
    let total_added: u64 = changes.files.iter().map(|f| f.added).sum();
    let total_removed: u64 = changes.files.iter().map(|f| f.removed).sum();
    assert_eq!(changes.added, total_added);
    assert_eq!(changes.removed, total_removed);
}

#[test]
fn file_changed_by_a_command_shows_up() {
    require_git();
    let dir = folder("by-command");
    let (snap, _root) = snapshotter("by-command");

    write(&dir.join("code.rs"), "fn main() {}\n");
    let start = snap.snapshot(&dir).expect("start");

    // A change made by a command (the way a bash tool call would), not by
    // the agent's own file tools.
    let status = Command::new("sh")
        .current_dir(&dir)
        .args(["-c", "printf 'fn main() {\\n    println!(1);\\n}\\n' > code.rs"])
        .output()
        .expect("sh spawn");
    assert!(status.status.success());

    let end = snap.snapshot(&dir).expect("end");
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert_eq!(changes.files.len(), 1);
    let file = &changes.files[0];
    assert_eq!(file.path, "code.rs");
    assert_eq!(file.status, FileStatus::Modified);
    assert!(file.diff.contains("+    println!(1);"));
}

#[test]
fn ignored_files_stay_out() {
    require_git();
    let dir = folder("ignored");
    let (snap, _root) = snapshotter("ignored");

    write(&dir.join(".gitignore"), "secret.txt\nbuild/\n");
    write(&dir.join("kept.txt"), "kept\n");
    write(&dir.join("secret.txt"), "hidden\n");
    write(&dir.join("build/out.txt"), "artifact\n");
    let start = snap.snapshot(&dir).expect("start");

    // Change the ignored files: the snapshot must not see them.
    write(&dir.join("secret.txt"), "hidden again\n");
    write(&dir.join("build/out.txt"), "artifact again\n");
    let end = snap.snapshot(&dir).expect("end");
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert!(
        changes.is_empty(),
        "ignored changes must not show: {:?}",
        changes.files.iter().map(|f| &f.path).collect::<Vec<_>>()
    );

    // A tracked file still shows.
    write(&dir.join("kept.txt"), "kept changed\n");
    let end2 = snap.snapshot(&dir).expect("end2");
    let changes2 = snap.diff(&dir, &end.tree, &end2.tree).expect("diff2");
    assert_eq!(changes2.files.len(), 1);
    assert_eq!(changes2.files[0].path, "kept.txt");
}

#[test]
fn commit_during_the_turn_still_shows_its_changes() {
    require_git();
    let dir = folder("committed");
    let (snap, _root) = snapshotter("committed");

    // The folder is its own git repo, as a real project is.
    run(&dir, &["init", "-q", "-b", "main"]);
    write(&dir.join("tracked.rs"), "fn a() {}\n");
    run(&dir, &["add", "-A"]);
    run(&dir, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-qm", "first"]);

    let start = snap.snapshot(&dir).expect("start");

    // During the turn the model's bash call changes a file AND commits it.
    write(&dir.join("tracked.rs"), "fn a() { b(); }\nfn b() {}\n");
    run(&dir, &["add", "-A"]);
    run(&dir, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-qm", "second"]);

    let end = snap.snapshot(&dir).expect("end");
    // The trees capture work-tree content, not any repo's HEAD: the commit
    // does not hide the change.
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "tracked.rs");
    assert_eq!(changes.files[0].status, FileStatus::Modified);
    assert!(changes.files[0].diff.contains("+fn b() {}"));
}

#[test]
fn folder_without_git_works() {
    require_git();
    let dir = folder("no-git");
    assert!(!dir.join(".git").exists());
    let (snap, _root) = snapshotter("no-git");

    write(&dir.join("plain.txt"), "hello\n");
    let start = snap.snapshot(&dir).expect("start");
    write(&dir.join("plain.txt"), "hello changed\n");
    write(&dir.join("extra.txt"), "extra\n");
    let end = snap.snapshot(&dir).expect("end");

    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert_eq!(changes.files.len(), 2);
}

#[test]
fn project_git_is_byte_identical_before_and_after() {
    require_git();
    let dir = folder("git-untouched");
    let (snap, _root) = snapshotter("git-untouched");

    // A real project .git with objects, refs, config and an index.
    run(&dir, &["init", "-q", "-b", "main"]);
    write(&dir.join("a.txt"), "a\n");
    write(&dir.join(".gitignore"), "ignored.txt\n");
    write(&dir.join("ignored.txt"), "x\n");
    run(&dir, &["add", "-A"]);
    run(&dir, &["-c", "user.name=T", "-c", "user.email=t@t", "commit", "-qm", "one"]);
    write(&dir.join("a.txt"), "a changed\n");
    run(&dir, &["add", "-A"]); // stages, leaving the index dirty

    let before = fingerprint(&dir.join(".git"));
    assert!(!before.is_empty(), "the project .git must have content");

    // Snapshots with changes around the fingerprint.
    write(&dir.join("b.txt"), "b\n");
    let start = snap.snapshot(&dir).expect("start");
    write(&dir.join("b.txt"), "b changed\n");
    write(&dir.join("a.txt"), "a changed twice\n");
    let end = snap.snapshot(&dir).expect("end");
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert_eq!(changes.files.len(), 2);

    let after = fingerprint(&dir.join(".git"));
    assert_eq!(
        before, after,
        "the project's .git must be byte-identical before and after"
    );
}

#[test]
fn git_dir_is_mode_0700_and_reused_between_turns() {
    require_git();
    let dir = folder("reuse");
    let (snap, _root) = snapshotter("reuse");

    write(&dir.join("x.txt"), "1\n");
    let first = snap.snapshot(&dir).expect("first");
    let git_dir = snap.root().join(hash_name(&dir));
    assert!(git_dir.is_dir(), "the git dir must exist: {}", git_dir.display());
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(&git_dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "the git dir must be 0700, got {mode:o}");

    // The second turn reuses the same dir: no re-creation, new tree.
    write(&dir.join("x.txt"), "2\n");
    let second = snap.snapshot(&dir).expect("second");
    assert_ne!(first.tree, second.tree);
    assert!(git_dir.join("objects").is_dir());
    assert!(git_dir.join("HEAD").is_file());
}

/// The git dir name the snapshotter derives for `folder` (FNV-1a 64 of the
/// canonical path), recomputed here so the test can locate the dir.
fn hash_name(folder: &Path) -> String {
    let text = folder.to_string_lossy();
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in text.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

#[test]
fn home_and_root_are_refused() {
    require_git();
    let (snap, _root) = snapshotter("refusals");

    let home = std::env::var_os("HOME").expect("HOME for the refusal test");
    let err = snap.snapshot(Path::new(&home)).unwrap_err();
    assert!(err.contains("refusing"), "HOME refusal: {err}");

    let err = snap.snapshot(Path::new("/")).unwrap_err();
    assert!(err.contains("refusing"), "/ refusal: {err}");

    // The guard is the folder itself: a normal folder never trips it.
    let sub = folder("refusals-sub");
    write(&sub.join("f.txt"), "x\n");
    snap.snapshot(&sub).expect("a normal folder snapshots");
}

#[test]
fn timeout_leaves_no_lock_and_the_next_turn_works() {
    require_git();
    let dir = folder("timeout");
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshot-root-timeout");
    let _ = fs::remove_dir_all(&root);

    // Enough files that `git add -A` cannot finish inside a zero-length
    // budget: the first snapshot times out for sure.
    for i in 0..400 {
        write(&dir.join(format!("f{i:03}.txt")), &format!("content {i}\n"));
    }
    let dead = Snapshotter::new(root.clone(), Duration::ZERO);
    let err = dead.snapshot(&dir).expect_err("a zero budget must time out");
    assert!(err.contains("timed out"), "expected a timeout: {err}");

    // The killed git must not leave a stale index.lock.
    let git_dir = root.join(hash_name(&dir));
    assert!(
        !git_dir.join("index.lock").exists(),
        "the killed git left a stale index.lock"
    );

    // The turn after the timeout works: a normal snapshotter snapshots the
    // same folder, and a change shows up.
    let snap = Snapshotter::new(root, Duration::from_secs(2));
    let start = snap.snapshot(&dir).expect("snapshot after the timeout");
    write(&dir.join("f000.txt"), "changed after a timeout\n");
    let end = snap.snapshot(&dir).expect("end snapshot");
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");
    assert_eq!(changes.files.len(), 1);
    assert_eq!(changes.files[0].path, "f000.txt");
    assert!(changes.files[0].diff.contains("+changed after a timeout"));
}

#[test]
fn missing_folder_is_an_error_not_a_panic() {
    require_git();
    let (snap, _root) = snapshotter("missing");
    let missing = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("snapshot-does-not-exist-42");
    let _ = fs::remove_dir_all(&missing);
    let err = snap.snapshot(&missing).unwrap_err();
    assert!(err.contains(&missing.display().to_string()), "{err}");
}

#[test]
fn payload_caps_files_and_marks_cuts() {
    // More files than the cap: the payload carries at most MAX_FILES and
    // says the list was cut.
    let files = (0..MAX_FILES + 50)
        .map(|i| dsh_agent::snapshot::ChangedFile {
            path: format!("file{i:04}.txt"),
            old_path: None,
            status: FileStatus::Modified,
            added: 1,
            removed: 1,
            binary: false,
            diff: format!("+line {i}\n-line {i}\n"),
            diff_cut: false,
        })
        .collect();
    let changes = Changes {
        files,
        added: (MAX_FILES + 50) as u64,
        removed: (MAX_FILES + 50) as u64,
        files_cut: false,
        total_cut: false,
    };
    let payload = changes.payload();
    assert_eq!(payload["files"].as_array().unwrap().len(), MAX_FILES);
    assert_eq!(payload["filesCut"], serde_json::json!(true));
    assert_eq!(payload["totalCut"], serde_json::json!(false));
}

#[test]
fn payload_drops_diffs_over_the_total_cap() {
    // One file whose diff alone goes over the total cap.
    let big_diff = "+x\n".repeat(MAX_TOTAL_BYTES); // > 300 KB
    let changes = Changes {
        files: vec![dsh_agent::snapshot::ChangedFile {
            path: "big.txt".to_string(),
            old_path: None,
            status: FileStatus::Modified,
            added: MAX_TOTAL_BYTES as u64,
            removed: 0,
            binary: false,
            diff: big_diff,
            diff_cut: false,
        }],
        added: MAX_TOTAL_BYTES as u64,
        removed: 0,
        files_cut: false,
        total_cut: false,
    };
    let payload = changes.payload();
    assert_eq!(payload["totalCut"], serde_json::json!(true));
    assert_eq!(payload["files"][0]["diff"], serde_json::json!(""));
    assert_eq!(payload["files"][0]["diffCut"], serde_json::json!(true));
    // The counts survive the cut: the card header still reads correctly.
    assert_eq!(payload["added"], serde_json::json!(MAX_TOTAL_BYTES as u64));
    let bytes = serde_json::to_vec(&payload).unwrap();
    assert!(
        bytes.len() <= MAX_TOTAL_BYTES,
        "the capped payload must fit: {} bytes",
        bytes.len()
    );
}

#[test]
fn diff_lines_are_cut_with_a_marker() {
    // A diff of more than MAX_DIFF_LINES lines: the file's diff is cut at
    // the cap and carries the clear marker with the dropped count.
    let dir = folder("diff-cut");
    let (snap, _root) = snapshotter("diff-cut");

    write(&dir.join("f.txt"), "line\n");
    let start = snap.snapshot(&dir).expect("start");

    let many: String = (0..MAX_DIFF_LINES + 120)
        .map(|i| format!("line {i}\n"))
        .collect();
    write(&dir.join("f.txt"), &many);
    let end = snap.snapshot(&dir).expect("end");
    let changes = snap.diff(&dir, &start.tree, &end.tree).expect("diff");

    let file = &changes.files[0];
    assert!(file.diff_cut, "the diff must be marked cut");
    let lines: Vec<&str> = file.diff.lines().collect();
    // The cap plus the marker line.
    assert_eq!(lines.len(), MAX_DIFF_LINES + 1);
    assert!(
        lines[MAX_DIFF_LINES].starts_with("[… diff cut:")
            && lines[MAX_DIFF_LINES].contains("more lines]"),
        "the marker must be the last line: {}",
        lines[MAX_DIFF_LINES]
    );
}
