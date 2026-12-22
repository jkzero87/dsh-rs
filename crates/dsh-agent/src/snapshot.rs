//! Per-turn file-change snapshots through `git` with a PRIVATE git dir
//! ("Files changed per turn, in colour", piece 11).
//!
//! Every turn the serve layer snapshots the session folder twice — once at
//! the turn start (before the first tool runs) and once at the turn end (also
//! when the turn is stopped or fails) — and diffs the two trees. The diff
//! feeds the `session.changes` notification and the `changes/turn-N.json`
//! file beside the session log; the window turns them into the per-turn card.
//!
//! The snapshot never touches the project's own `.git`:
//!
//! - the git dir is `~/.local/share/dsh-rs/snapshots/<hash of the folder
//!   path>`, mode 0700, created on demand and reused between turns; the work
//!   tree is the session folder;
//! - every `git` run carries `GIT_DIR`, `GIT_WORK_TREE`,
//!   `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`, so git reads
//!   no config from the project's `.git` (nor from `~/.gitconfig` or
//!   `/etc/gitconfig`) and can only write inside the private dir;
//! - `-c core.fsmonitor=false -c core.hooksPath=/dev/null` keep a project's
//!   fsmonitor hook or hooks from running behind the agent's back.
//!
//! A snapshot is `git add -A` followed by `git write-tree`, which respects
//! the project's `.gitignore` files (ignore rules live in the work tree, not
//! in the git config). A diff is a comparison of two trees
//! (`git diff-tree`), so a `git commit` made during the turn still shows its
//! changes: the trees capture work-tree content, not any repo's HEAD.
//!
//! Every git command is bounded by a time limit (2 s per snapshot by
//! default). On a timeout, any error, or a folder that is `$HOME` or `/`
//! there are no changes for that turn: the caller gets one error string,
//! logs one line and the turn continues — a snapshot can never fail a turn.
//! A killed `git` (the timeout path) must not leave a stale `index.lock`
//! behind, so the lock is removed after the kill and the next snapshot works.

use std::collections::HashMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// The snapshot git dirs live under `$HOME/.local/share/dsh-rs/snapshots`.
pub const DEFAULT_SNAPSHOT_ROOT: &str = ".local/share/dsh-rs/snapshots";

/// The time limit of one snapshot (`git add -A` + `git write-tree` together).
pub const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

/// The limits of one changes payload (notification and `changes/turn-N.json`
/// alike): at most [`MAX_FILES`] files, at most [`MAX_DIFF_LINES`] diff lines
/// per file, at most [`MAX_TOTAL_BYTES`] in total. A payload over a limit
/// carries a clear cut mark.
pub const MAX_FILES: usize = 200;
pub const MAX_DIFF_LINES: usize = 400;
pub const MAX_TOTAL_BYTES: usize = 300 * 1024;

/// The poll interval of the timeout watch (see [`Snapshotter::run_git`]).
const POLL: Duration = Duration::from_millis(10);

/// One turn's snapshot: the tree OID `git write-tree` produced and how long
/// the whole snapshot took (the caller measures first vs later snapshots).
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub tree: String,
    pub took: Duration,
}

/// What happened to one file between two trees.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl FileStatus {
    /// The wire word of the status.
    pub fn as_str(self) -> &'static str {
        match self {
            FileStatus::Added => "added",
            FileStatus::Modified => "modified",
            FileStatus::Deleted => "deleted",
            FileStatus::Renamed => "renamed",
        }
    }

    /// The status from a `git diff-tree --name-status` letter. Letters this
    /// module does not know map to `Modified` (a type change reads as one).
    fn from_git_letter(letter: u8) -> FileStatus {
        match letter {
            b'A' => FileStatus::Added,
            b'D' => FileStatus::Deleted,
            b'R' => FileStatus::Renamed,
            _ => FileStatus::Modified,
        }
    }
}

/// One changed file of a turn: its status, its line counts (full counts,
/// even when the diff below is cut) and its unified diff.
#[derive(Clone, Debug)]
pub struct ChangedFile {
    /// The file's path in the newer tree; for a rename, the new path.
    pub path: String,
    /// The old path of a rename, `None` for every other status.
    pub old_path: Option<String>,
    pub status: FileStatus,
    /// Added lines (0 for a binary file: git reports `-\t-` for those).
    pub added: u64,
    /// Removed lines.
    pub removed: u64,
    /// True for a binary file (the diff carries no lines for it).
    pub binary: bool,
    /// The file's unified diff, cut at [`MAX_DIFF_LINES`] lines; empty for a
    /// binary file.
    pub diff: String,
    /// True when the diff was cut at [`MAX_DIFF_LINES`] lines.
    pub diff_cut: bool,
}

/// One turn's changes: every file that differs between the two trees, with
/// the payload limits applied when the payload is built.
#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub files: Vec<ChangedFile>,
    /// Total added lines over every file (binary files contribute 0).
    pub added: u64,
    /// Total removed lines.
    pub removed: u64,
    /// True when more than [`MAX_FILES`] files changed and the list was cut.
    pub files_cut: bool,
    /// True when the payload went over [`MAX_TOTAL_BYTES`] and diffs were
    /// dropped (or the file list cut) to fit.
    pub total_cut: bool,
}

impl Changes {
    /// True when no file changed between the two trees.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The wire/persisted form of the changes, as the `session.changes`
    /// notification params and the `changes/turn-N.json` file: the file list
    /// cut at [`MAX_FILES`], every diff cut at [`MAX_DIFF_LINES`] lines with
    /// a cut marker, the whole payload capped at [`MAX_TOTAL_BYTES`]. The
    /// turn number is added by the caller (serve), not stored here.
    ///
    /// The cap order: first every diff goes (counts and statuses stay), and
    /// only if the payload is still over the cap the file list is cut —
    /// `filesCut` then tells the window the list is short.
    pub fn payload(&self) -> serde_json::Value {
        use serde_json::{json, Value};
        let mut files: Vec<Value> = self
            .files
            .iter()
            .take(MAX_FILES)
            .map(|f| {
                json!({
                    "path": f.path,
                    "oldPath": f.old_path,
                    "status": f.status.as_str(),
                    "added": f.added,
                    "removed": f.removed,
                    "binary": f.binary,
                    "diff": f.diff,
                    "diffCut": f.diff_cut,
                })
            })
            .collect();
        let mut files_cut = self.files.len() > MAX_FILES;
        let mut payload = json!({
            "files": files.clone(),
            "added": self.added,
            "removed": self.removed,
            "filesCut": files_cut,
            "totalCut": false,
        });
        // Over the total cap: drop every diff first (the counts and the
        // file list are the card's substance; the diff is one click away
        // and the next turn re-snapshots anyway).
        if payload_len(&payload) > MAX_TOTAL_BYTES {
            for file in &mut files {
                if file.get("diff").and_then(Value::as_str).is_some_and(|d| !d.is_empty()) {
                    file["diff"] = json!("");
                    file["diffCut"] = json!(true);
                }
            }
            payload["files"] = Value::Array(files.clone());
            payload["totalCut"] = json!(true);
            // Still over (many files with long paths): cut the list too.
            while payload_len(&payload) > MAX_TOTAL_BYTES && files.len() > 1 {
                files.pop();
                files_cut = true;
            }
            payload["files"] = Value::Array(files);
            payload["filesCut"] = json!(files_cut);
        }
        payload
    }
}

/// The serialized size of a payload value, for the total cap.
fn payload_len(value: &serde_json::Value) -> usize {
    serde_json::to_vec(value).map(|v| v.len()).unwrap_or(usize::MAX)
}

/// Takes snapshots of one folder and diffs its trees. Stateless: the git
/// dir is derived from the folder path on every call, so one snapshotter
/// serves every session (the git dir is shared per folder by design).
pub struct Snapshotter {
    /// The root the per-folder git dirs live under.
    root: PathBuf,
    /// The time limit of one snapshot.
    timeout: Duration,
    /// One lock per git dir: two sessions of the same server that share a
    /// folder (piece 8c runs sessions at the same time) snapshot that folder
    /// one after the other, never two `git add -A` over one index at once.
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
}

impl Snapshotter {
    /// A snapshotter over `root` with the given per-snapshot time limit.
    pub fn new(root: PathBuf, timeout: Duration) -> Self {
        Self {
            root,
            timeout,
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// The snapshotter of the real app: `~/.local/share/dsh-rs/snapshots`.
    /// `Err` when the home directory cannot be resolved.
    pub fn from_home(timeout: Duration) -> Result<Self, String> {
        let home = home_dir().ok_or("cannot resolve HOME for the snapshot root")?;
        Ok(Self::new(
            home.join(DEFAULT_SNAPSHOT_ROOT),
            timeout,
        ))
    }

    /// The root this snapshotter writes under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Snapshots `folder`: `git add -A` + `git write-tree` against the
    /// folder's private git dir, both under one [`SNAPSHOT_TIMEOUT`]-style
    /// deadline (the whole snapshot, not each command, is bounded).
    ///
    /// `Ok` carries the tree OID and the measured time. `Err` (timeout, any
    /// git failure, a folder that is `$HOME` or `/`, a missing folder) means
    /// there are no changes for the turn: the caller logs one line and the
    /// turn goes on.
    pub fn snapshot(&self, folder: &Path) -> Result<Snapshot, String> {
        let started = Instant::now();
        let folder = self.resolve_folder(folder)?;
        let git_dir = self.ensure_git_dir(&folder)?;
        // One snapshot of a git dir at a time: the lock waits for a sibling
        // session's snapshot of the same folder, so the two never race over
        // the index. The wait is outside the deadline below: a queued
        // snapshot still gets its full time limit once it starts.
        let lock = self.folder_lock(&git_dir);
        let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let deadline = Instant::now() + self.timeout;

        self.run_git(&git_dir, &folder, &["add", "-A"], deadline)?;
        let out = self.run_git(&git_dir, &folder, &["write-tree"], deadline)?;
        let tree = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if tree.is_empty() {
            return Err("git write-tree produced no tree".to_string());
        }
        Ok(Snapshot {
            tree,
            took: started.elapsed(),
        })
    }

    /// The lock of one git dir, created on first use: the map holds one
    /// `Arc<Mutex<()>>` per git dir for the snapshotter's whole life.
    fn folder_lock(&self, git_dir: &Path) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(locks.entry(git_dir.to_path_buf()).or_default())
    }

    /// Diffs two trees of `folder`'s git dir: every file that differs
    /// between them, with status, line counts and per-file unified diffs
    /// (cut at [`MAX_DIFF_LINES`] lines). `old_tree` and `new_tree` are tree
    /// OIDs earlier snapshots produced; equal trees give an empty `Changes`.
    pub fn diff(&self, folder: &Path, old_tree: &str, new_tree: &str) -> Result<Changes, String> {
        if old_tree == new_tree {
            return Ok(Changes::default());
        }
        let folder = self.resolve_folder(folder)?;
        let git_dir = self.git_dir_of(&folder)?;
        // One deadline for the three diff commands: they read trees only
        // (no work-tree scan), so they are fast; the deadline keeps a wedged
        // git from hanging the turn's end anyway.
        let deadline = Instant::now() + self.timeout;

        let status = self.run_git(
            &git_dir,
            &folder,
            &["diff-tree", "-r", "-M", "--name-status", "-z", old_tree, new_tree],
            deadline,
        )?;
        let numstat = self.run_git(
            &git_dir,
            &folder,
            &["diff-tree", "-r", "-M", "--numstat", "-z", old_tree, new_tree],
            deadline,
        )?;
        let patch = self.run_git(
            &git_dir,
            &folder,
            &["diff-tree", "-r", "-M", "-p", old_tree, new_tree],
            deadline,
        )?;

        let mut files = parse_name_status_z(&status.stdout);
        if files.is_empty() {
            return Ok(Changes::default());
        }
        attach_numstat(&mut files, &numstat.stdout);
        attach_diffs(&mut files, &patch.stdout);

        let added = files.iter().map(|f| f.added).sum();
        let removed = files.iter().map(|f| f.removed).sum();
        Ok(Changes {
            files,
            added,
            removed,
            files_cut: false,
            total_cut: false,
        })
    }

    /// The canonical absolute path of `folder`, refusing `$HOME` and `/`
    /// themselves: snapshotting those would sweep the whole home (or the
    /// whole disk) into the private object store.
    fn resolve_folder(&self, folder: &Path) -> Result<PathBuf, String> {
        let canonical = folder
            .canonicalize()
            .map_err(|e| format!("{}: {e}", folder.display()))?;
        if canonical == Path::new("/") {
            return Err("refusing to snapshot /".to_string());
        }
        if let Some(home) = home_dir()
            && let Ok(home) = home.canonicalize()
            && canonical == home
        {
            return Err("refusing to snapshot $HOME".to_string());
        }
        Ok(canonical)
    }

    /// The private git dir of an already-canonical folder path:
    /// `<root>/<fnv1a hash of the path>`, mode 0700, with `HEAD`, `objects/`
    /// and `refs/` in place (git calls a dir without them "not a git
    /// repository" even under `GIT_DIR`). Reused between turns.
    fn ensure_git_dir(&self, folder: &Path) -> Result<PathBuf, String> {
        let dir = self.root.join(hash_dir_name(folder));
        ensure_dir_0700(&self.root)?;
        ensure_dir_0700(&dir)?;
        ensure_dir_0700(&dir.join("objects"))?;
        ensure_dir_0700(&dir.join("refs"))?;
        let head = dir.join("HEAD");
        if !head.exists() {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&head)
                .map_err(|e| format!("opening {}: {e}", head.display()))?;
            file.write_all(b"ref: refs/heads/main\n")
                .map_err(|e| format!("writing {}: {e}", head.display()))?;
        }
        Ok(dir)
    }

    /// The git dir of a folder whose snapshot already ran (the diff path:
    /// the snapshot created the dir).
    fn git_dir_of(&self, folder: &Path) -> Result<PathBuf, String> {
        let dir = self.root.join(hash_dir_name(folder));
        if !dir.is_dir() {
            return Err(format!(
                "no snapshot git dir for {}: run a snapshot first",
                folder.display()
            ));
        }
        Ok(dir)
    }

    /// One `git` run against `git_dir` with `work_tree`, bounded by
    /// `deadline`. stdout and stderr go to temp files inside the git dir (a
    /// pipe would deadlock when a large diff fills the buffer while the
    /// watch polls), the process is polled with `try_wait`, and on the
    /// deadline it is killed — and its stale `index.lock` removed, so the
    /// next snapshot of the folder is not blocked by the kill.
    fn run_git(
        &self,
        git_dir: &Path,
        work_tree: &Path,
        args: &[&str],
        deadline: Instant,
    ) -> Result<GitOut, String> {
        let tag = format!(".snapshot-{}", std::process::id());
        let out_path = git_dir.join(format!("{tag}-out"));
        let err_path = git_dir.join(format!("{tag}-err"));
        // A previous run of this process died before cleaning up: start fresh.
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&err_path);
        let out_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&out_path)
            .map_err(|e| format!("opening {}: {e}", out_path.display()))?;
        let err_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&err_path)
            .map_err(|e| format!("opening {}: {e}", err_path.display()))?;

        let mut cmd = Command::new("git");
        cmd.current_dir(work_tree)
            // Never let a project's fsmonitor or hooks run behind the
            // agent's back; the env below keeps the project's .git out of
            // the config chain entirely.
            .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .env("GIT_DIR", git_dir)
            .env("GIT_WORK_TREE", work_tree)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // An inherited GIT_INDEX_FILE would point the add at another
            // repo's index.
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_file))
            .stderr(Stdio::from(err_file));

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "spawning git {}: {e}",
                args.first().unwrap_or(&"?")
            )
        })?;
        let mut timed_out = false;
        let mut status: Option<std::process::ExitStatus> = None;
        loop {
            match child.try_wait() {
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        timed_out = true;
                        break;
                    }
                    thread::sleep(POLL);
                }
                Ok(Some(s)) => {
                    status = Some(s);
                    break;
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("waiting for git {}: {e}", args[0]));
                }
            }
        }
        // The killed git's lock must not outlive the kill: the next `add`
        // would fail with "index.lock: File exists".
        if timed_out {
            let _ = std::fs::remove_file(git_dir.join("index.lock"));
            let _ = std::fs::remove_file(&out_path);
            let _ = std::fs::remove_file(&err_path);
            return Err(format!(
                "git {} timed out after {}ms",
                args.join(" "),
                self.timeout.as_millis()
            ));
        }
        let stdout = std::fs::read(&out_path).unwrap_or_default();
        let stderr = std::fs::read(&err_path).unwrap_or_default();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&err_path);

        let code = status.and_then(|s| s.code());
        if status.is_some_and(|s| !s.success()) {
            let detail = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if detail.is_empty() {
                format!("exit {}", code.unwrap_or(-1))
            } else {
                detail
            };
            return Err(format!("git {} failed: {detail}", args.join(" ")));
        }
        Ok(GitOut {
            stdout,
            stderr,
            code,
        })
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The home directory from the environment (`HOME`), as `session_log.rs`
/// reads it: no `getpwuid` fallback here — a session always has a home.
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// The git dir name of a folder path: FNV-1a 64 of the canonical path's
/// bytes, hex encoded. Deterministic across runs and processes (unlike
/// `DefaultHasher`), so the same folder reuses the same git dir between
/// turns; 64 bits make a collision between real folders negligible.
fn hash_dir_name(folder: &Path) -> String {
    let text = folder.to_string_lossy();
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in text.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Creates `dir` (and every missing parent) with mode 0700, like the session
/// log's own helper: the private git dirs must not be world-readable. Mode
/// 0700 carries no group/other bits, so the umask cannot widen it; the
/// explicit `set_permissions` pins the created dir itself.
fn ensure_dir_0700(dir: &Path) -> Result<(), String> {
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir)
        .map_err(|e| format!("creating {}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("setting 0700 on {}: {e}", dir.display()))?;
    Ok(())
}

/// Parses `git diff-tree -r -M --name-status -z` output: a NUL-separated
/// sequence of `STATUS\0path\0`, where a rename/copy carries `STATUS\0old
/// \0new\0`. The letters map through [`FileStatus::from_git_letter`]; a
/// copy reads as an added file. A truncated final record is dropped.
fn parse_name_status_z(out: &[u8]) -> Vec<ChangedFile> {
    let text = String::from_utf8_lossy(out);
    let tokens: Vec<&str> = text.split('\0').collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        if token.is_empty() {
            i += 1;
            continue;
        }
        let letter = token.as_bytes()[0];
        // A rename/copy letter (R###/C###) is followed by two paths; every
        // other status by one. A record whose paths are missing (truncated
        // output) ends the walk.
        let two_paths = letter == b'R' || letter == b'C';
        let need = if two_paths { 2 } else { 1 };
        if i + need >= tokens.len() {
            break;
        }
        let old_path = if two_paths {
            Some(tokens[i + 1].to_string())
        } else {
            None
        };
        let path = tokens[i + need].to_string();
        let status = if letter == b'C' {
            FileStatus::Added
        } else {
            FileStatus::from_git_letter(letter)
        };
        files.push(ChangedFile {
            path,
            old_path,
            status,
            added: 0,
            removed: 0,
            binary: false,
            diff: String::new(),
            diff_cut: false,
        });
        i += need + 1;
    }
    files
}

/// Attaches the numstat line counts to the files parsed from name-status.
/// Both commands run with the same options, so their entries come in the
/// same order. The `-z` numstat form is `added\tremoved\tpath\0`, where a
/// rename carries an empty path field followed by the old and new paths;
/// binary files carry `-\t-`.
fn attach_numstat(files: &mut [ChangedFile], out: &[u8]) {
    let text = String::from_utf8_lossy(out);
    let tokens: Vec<&str> = text.split('\0').collect();
    let mut i = 0;
    for file in files.iter_mut() {
        let Some(record) = tokens.get(i) else { break };
        let mut parts = record.split('\t');
        let added = parts.next().unwrap_or("-");
        let removed = parts.next().unwrap_or("-");
        let path = parts.next().unwrap_or("");
        let (added, removed) = if added == "-" || removed == "-" {
            file.binary = true;
            (0, 0)
        } else {
            (added.parse().unwrap_or(0), removed.parse().unwrap_or(0))
        };
        file.added = added;
        file.removed = removed;
        i += 1;
        // A rename's record has an empty path field: the old and new paths
        // follow as their own NUL-separated tokens.
        if path.is_empty() {
            i += 2;
        }
    }
}

/// Splits `git diff-tree -p` output into one section per `diff --git` header
/// and attaches each section to its file, cut at [`MAX_DIFF_LINES`] lines.
/// The sections come in the same order as the name-status entries; when the
/// counts disagree (a format the parser does not know), the files keep their
/// empty diffs rather than get wrong ones.
fn attach_diffs(files: &mut [ChangedFile], out: &[u8]) {
    let text = String::from_utf8_lossy(out);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut sections: Vec<String> = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("diff --git ") {
            if let Some(s) = start {
                sections.push(lines[s..idx].concat());
            }
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        sections.push(lines[s..].concat());
    }
    if sections.len() != files.len() {
        return;
    }
    for (file, section) in files.iter_mut().zip(sections) {
        if file.binary {
            continue;
        }
        let (diff, cut) = cut_diff_lines(&section);
        file.diff = diff;
        file.diff_cut = cut;
    }
}

/// Cuts a diff section at [`MAX_DIFF_LINES`] lines, appending a clear cut
/// marker when lines were dropped. The marker itself is not counted against
/// the cap.
fn cut_diff_lines(section: &str) -> (String, bool) {
    let mut lines: Vec<&str> = section.split('\n').collect();
    // A trailing empty element from the final newline is not a line.
    if lines.len() > 1 && lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.len() <= MAX_DIFF_LINES {
        return (section.to_string(), false);
    }
    let dropped = lines.len() - MAX_DIFF_LINES;
    let mut out = lines[..MAX_DIFF_LINES].join("\n");
    out.push_str(&format!("\n[… diff cut: {dropped} more lines]"));
    (out, true)
}

/// The outcome of one git run: captured streams and exit code.
struct GitOut {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
}

impl std::fmt::Debug for GitOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitOut")
            .field("stdout_len", &self.stdout.len())
            .field("stderr_len", &self.stderr.len())
            .field("code", &self.code)
            .finish()
    }
}
