//! hands — the hands of the pair (piece 12b): the git that moves the work.
//! The Board decides; the hands move the work with git. No Board, no model
//! and no window live here.
//!
//! Three clones sit under `home`: `a` and `b` for the two agents, and
//! `join`, a third clone that runs every test before the main repo moves.
//! Each is a full clone made with `git clone`, not a worktree: a worktree
//! commits into the main repo's .git, outside the folder the sandbox lets a
//! session write. Each agent has its own full clone, so it can commit inside
//! its sandbox.
//!
//! An agent's *line* is its commits that are not joined yet: the last `open`
//! commits of branch main in its copy, ending at the tip the caller counted;
//! the caller counts them. The main repo is the user's repo, on branch main.
//!
//! [`Hands::update`] puts a line on top of what main has now before a write
//! or a fix. [`Hands::work`] reports what a write or a fix did.
//! [`Hands::show`] and [`Hands::hide`] are a review: the reviewer checks out
//! the other agent's commit detached, reads its diff, then goes back to its
//! own branch main. [`Hands::peek`] and [`Hands::keep`] are the work ahead:
//! peek puts the other agent's right-now state in the waiting agent's copy,
//! keep saves what the work ahead did under `refs/ahead/<id>` and brings the
//! copy back to main. [`Hands::join`] cherry-picks the first commits of a line
//! into the join clone on top of what main has now, runs the checks the
//! change needs there, and only then fast-forwards the main repo's branch
//! main.
//!
//! Always the other copy's branch main is read, never its HEAD: that agent
//! may be reviewing, with its copy detached on another commit.
//!
//! Git runs with [`std::process::Command`] and separate arguments, never
//! through a shell. Errors are String and carry git's own text. A check
//! runs with dsh-exec's scrubbed environment (`target_env`), nothing else
//! leaves std. The main repo changes only in the last step of a join;
//! nothing is pushed.

use crate::Agent;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// A one-shot gate. The early write waits on it before its peek, so a test
/// can hold the peek until the other agent's base is capturable.
#[derive(Default)]
pub struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    /// A closed gate.
    pub fn new() -> Gate {
        Gate::default()
    }
    /// Open it: every wait returns.
    pub fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
    /// Wait until it is open.
    pub fn wait(&self) {
        let mut g = self.open.lock().unwrap();
        while !*g {
            g = self.cv.wait(g).unwrap();
        }
    }
}

/// One check a join may run, in order, inside the join copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Where the check runs; inside the join copy.
    pub dir: PathBuf,
    /// args[0] is the program, the rest its arguments.
    pub args: Vec<String>,
    /// The paths of the change that decide when a join runs this check: a
    /// join runs it only when a file the join changes is one of these paths
    /// or inside one. Empty — a --check value and a string check — always
    /// runs.
    pub paths: Vec<String>,
}

/// How a join ends.
#[derive(Debug)]
pub enum Joined {
    /// A cherry-pick conflicted: the files it named, the cherry-pick
    /// aborted, the line left as it was.
    Conflict(Vec<String>),
    /// A check failed, or passed its limit: which check, and the last 4000
    /// characters of its output from the join log.
    Red { check: Check, tail: String },
    /// The main repo could not take the join: why.
    Blocked(String),
    /// The main repo took the join.
    Done,
}

/// The head of a line after [`Hands::update`].
#[derive(Debug)]
pub struct Start {
    /// The head of the line after this.
    pub commit: String,
    /// True when the open commits sit on top of what main has now; false
    /// when the rebase conflicted and the line was left as it was.
    pub on_top: bool,
}

/// What [`Hands::work`] reports after a write or a fix.
#[derive(Debug)]
pub struct Work {
    /// How many commits since start_commit.
    pub commits: usize,
    /// The paths those commits changed, with --no-renames.
    pub files: Vec<String>,
    /// Paths changed or new but not committed.
    pub left: Vec<String>,
    /// The hash of the line's last commit, the new tip of the line.
    pub head: String,
}

/// What [`Hands::keep`] saved of a work ahead.
#[derive(Debug, Clone)]
pub struct Kept {
    /// The commit the work ahead started from.
    pub start: String,
    /// The tip the work ahead ended at.
    pub tip: String,
    /// How many commits since start.
    pub commits: usize,
    /// The paths those commits changed, with --no-renames.
    pub files: Vec<String>,
    /// The subjects of those commits, oldest first. The draft of the other
    /// agent is the start itself, so it is never among them.
    pub subjects: Vec<String>,
}

/// What [`Hands::peek`] leaves: the commit the work ahead starts from — the
/// head of the copy after the draft — and the commit branch main had before
/// peek, which [`Hands::keep`] brings back whatever the work ahead did.
#[derive(Debug, Clone)]
pub struct Peeked {
    pub start: String,
    pub main: String,
}

/// One part of a join: the first `commits` of the `open` commits of one
/// agent's line, ending at `tip`. A join is a list of parts, at most one part
/// per line; a normal join is a list of one part.
pub struct Part {
    pub agent: Agent,
    pub commits: usize,
    pub open: usize,
    pub tip: String,
}

/// The hands: the main repo and the folder that holds the three clones.
pub struct Hands {
    main_repo: PathBuf,
    home: PathBuf,
    /// The gate the early write waits on before its peek, when a test has
    /// armed one; None otherwise, so the peek runs at once.
    early_gate: Mutex<Option<Arc<Gate>>>,
}

impl Hands {
    /// The hands of the pair: makes the copies that are missing under `home`
    /// — `a`, `b` and `join`, clones of the main repo — and reuses the
    /// others. Err when the main repo is not on branch main.
    pub fn open(main_repo: impl AsRef<Path>, home: impl AsRef<Path>) -> Result<Hands, String> {
        let main_repo = absolute(main_repo.as_ref())?;
        let home = absolute(home.as_ref())?;
        let branch = git(&main_repo, &["branch", "--show-current"])?;
        if branch.trim() != "main" {
            return Err(format!(
                "the main repo is not on branch main: it is on {}",
                branch.trim()
            ));
        }
        std::fs::create_dir_all(&home)
            .map_err(|e| format!("cannot make {}: {e}", home.display()))?;
        for name in ["a", "b", "join"] {
            let dir = home.join(name);
            if dir.join(".git").exists() {
                continue; // reused
            }
            if dir.exists() {
                return Err(format!(
                    "{} exists but is not a git clone",
                    dir.display()
                ));
            }
            git(
                &home,
                &[
                    OsStr::new("clone"),
                    main_repo.as_os_str(),
                    dir.as_os_str(),
                ],
            )?;
        }
        Ok(Hands {
            main_repo,
            home,
            early_gate: Mutex::new(None),
        })
    }

    /// The copy of one agent: home/a or home/b.
    pub fn copy(&self, agent: Agent) -> PathBuf {
        self.home.join(agent_dir(agent))
    }

    /// Arm a gate the early write waits on before its peek, and return it so
    /// the caller can open it. Only the first call arms; later calls return
    /// the same gate.
    #[doc(hidden)]
    pub fn arm_early_gate(&self) -> Arc<Gate> {
        let mut slot = self.early_gate.lock().unwrap();
        slot.get_or_insert_with(|| Arc::new(Gate::new())).clone()
    }

    /// The armed early-peek gate, if any.
    #[doc(hidden)]
    pub fn early_gate(&self) -> Option<Arc<Gate>> {
        self.early_gate.lock().unwrap().clone()
    }

    /// Before a write or a fix: fetch origin main, then rebase the open
    /// commits onto what main has now, so the commits already joined drop
    /// out and the open ones sit on top. On a conflict the rebase is
    /// aborted, the line is left as it was, and on_top is false. commit is
    /// the head of the line after this.
    pub fn update(&self, agent: Agent, open: usize) -> Result<Start, String> {
        let dir = self.copy(agent);
        git(&dir, &["fetch", "origin", "main"])?;
        let onto = format!("HEAD~{open}");
        let args = ["rebase", "--onto", "origin/main", onto.as_str()];
        let out = run(&dir, &args)?;
        if !out.status.success() {
            if rebase_in_progress(&dir) {
                // A conflict: abort it and leave the line as it was.
                let _ = run(&dir, &["rebase", "--abort"]);
                let commit = head(&dir)?;
                return Ok(Start {
                    commit,
                    on_top: false,
                });
            }
            return Err(fail_text(&args, &out));
        }
        let commit = head(&dir)?;
        Ok(Start {
            commit,
            on_top: true,
        })
    }

    /// What origin main has now, as a commit of this copy: fetch it and
    /// return its head. The early write with an empty line uses it — there
    /// is no open commit to rebase, and the copy must sit on what main has
    /// now before the early commits are picked on top.
    pub fn fetch_main(&self, agent: Agent) -> Result<String, String> {
        let dir = self.copy(agent);
        git(&dir, &["fetch", "origin", "main"])?;
        let commit = git(&dir, &["rev-parse", "origin/main"])?;
        Ok(commit.trim().to_string())
    }

    /// After a write or a fix: what the line did since start_commit. Err
    /// when the copy is not on branch main, or when start_commit is no
    /// longer an ancestor of the line.
    pub fn work(&self, agent: Agent, start_commit: &str) -> Result<Work, String> {
        let dir = self.copy(agent);
        let branch = git(&dir, &["branch", "--show-current"])?;
        if branch.trim() != "main" {
            let where_ = if branch.trim().is_empty() {
                "a detached HEAD".to_string()
            } else {
                format!("branch {}", branch.trim())
            };
            return Err(format!(
                "the copy of {} is not on branch main: it is on {}",
                agent_dir(agent),
                where_
            ));
        }
        let ancestor = run(&dir, &["merge-base", "--is-ancestor", start_commit, "HEAD"])?;
        if !ancestor.status.success() {
            return Err(format!(
                "start_commit {start_commit} is not an ancestor of the line in {}",
                dir.display()
            ));
        }
        let range = format!("{start_commit}..HEAD");
        let count = git(&dir, &["rev-list", "--count", &range])?;
        let commits = count
            .trim()
            .parse::<usize>()
            .map_err(|e| format!("git rev-list --count: {e}"))?;
        let log = git(
            &dir,
            &["log", "--no-renames", "--name-only", "--pretty=format:", &range],
        )?;
        let mut files = Vec::new();
        for line in log.lines() {
            let file = line.trim();
            if !file.is_empty() && !files.iter().any(|f: &String| f == file) {
                files.push(file.to_string());
            }
        }
        let status = git(&dir, &["status", "--porcelain"])?;
        let mut left = Vec::new();
        for line in status.lines() {
            if line.len() < 4 {
                continue;
            }
            let path = &line[3..];
            // A rename reads "old -> new"; the new path is what is left.
            let path = match path.rfind(" -> ") {
                Some(i) => &path[i + 4..],
                None => path,
            };
            if !left.iter().any(|p: &String| p == path) {
                left.push(path.to_string());
            }
        }
        Ok(Work {
            commits,
            files,
            left,
            head: head(&dir)?,
        })
    }

    /// Before a review: fetch tip — the last commit the caller counted —
    /// from the other agent's copy, never the end of its branch main, that
    /// agent may have committed since the count. Check out detached the
    /// commit that is `back` commits before tip, and return the diff of the
    /// `commits` commits that end there. Err when the reviewer's copy has
    /// uncommitted changes.
    pub fn show(
        &self,
        reviewer: Agent,
        tip: &str,
        back: usize,
        commits: usize,
    ) -> Result<String, String> {
        let dir = self.copy(reviewer);
        let status = git(&dir, &["status", "--porcelain"])?;
        if !status.trim().is_empty() {
            return Err(format!(
                "the reviewer's copy has uncommitted changes:\n{}",
                status.trim_end()
            ));
        }
        let other = self.copy(reviewer.other());
        git(&dir, &[OsStr::new("fetch"), other.as_os_str(), OsStr::new(tip)])?;
        let end = tip.to_string();
        let target = if back == 0 {
            end.clone()
        } else {
            git(&dir, &["rev-parse", &format!("{end}~{back}")])?
                .trim()
                .to_string()
        };
        git(&dir, &["checkout", "--detach", &target])?;
        if commits == 0 {
            return Ok(String::new());
        }
        let from = git(&dir, &["rev-parse", &format!("{target}~{commits}")])?
            .trim()
            .to_string();
        git(&dir, &["diff", &from, &target])
    }

    /// After a review: back to branch main with a forced checkout and
    /// `git clean -fd`. Whatever the reviewer changed is thrown away;
    /// ignored files such as target/ stay.
    pub fn hide(&self, reviewer: Agent) -> Result<(), String> {
        let dir = self.copy(reviewer);
        git(&dir, &["checkout", "--force", "main"])?;
        git(&dir, &["clean", "-fd"])?;
        Ok(())
    }

    /// Before the work ahead: puts into the agent's copy what the other
    /// agent has right now, and returns the commit to start from with the
    /// commit branch main had before peek, which keep brings back whatever
    /// the work ahead did. Err when the agent's own copy has uncommitted
    /// changes, as show does.
    ///
    /// The HEAD of the other copy is fetched and checked out detached in
    /// the agent's copy; on top of it, what the other has not committed —
    /// changed, deleted and new files, binary files too, never the ignored
    /// ones — goes as one commit "the draft of the other agent", and no
    /// such commit when there is nothing. The other agent works in its
    /// copy at that moment: it is read only, and its index lock is never
    /// taken (`git --no-optional-locks`). A file that disappears while it
    /// is copied is not an error.
    ///
    /// Any error that comes once peek has started to change the copy —
    /// from the checkout on — returns the copy to main, clean, and the
    /// error still goes out: the agent's next write finds it on main.
    pub fn peek(&self, agent: Agent) -> Result<Peeked, String> {
        self.peek_with(agent, None)
    }

    /// As [`Hands::peek`], but the commit the copy starts from is `commit`
    /// — fetched from the other copy in place of its HEAD, where it stays
    /// reachable under `refs/early/<id>` — and no uncommitted file is
    /// looked at: there is no draft.
    pub fn peek_at(&self, agent: Agent, commit: &str) -> Result<Peeked, String> {
        self.peek_with(agent, Some(commit))
    }

    /// The peek itself, as [`Hands::peek`] and [`Hands::peek_at`]: the
    /// commit `at` of the other copy, or its HEAD when None.
    fn peek_with(&self, agent: Agent, at: Option<&str>) -> Result<Peeked, String> {
        let dir = self.copy(agent);
        let status = git(&dir, &["status", "--porcelain"])?;
        if !status.trim().is_empty() {
            return Err(format!(
                "the copy of {} has uncommitted changes:\n{}",
                agent_dir(agent),
                status.trim_end()
            ));
        }
        let other = self.copy(agent.other());
        // The commit to put in the copy: the HEAD of the other copy, or the
        // one given — read there only, never with its index lock.
        let tip = match at {
            None => git(&other, &["--no-optional-locks", "rev-parse", "HEAD"])?,
            Some(commit) => commit.to_string(),
        };
        let tip = tip.trim().to_string();
        // The commit branch main had before peek: keep brings it back
        // whatever the work ahead did to the copy.
        let main = git(&dir, &["rev-parse", "main"])?.trim().to_string();
        git(&dir, &[OsStr::new("fetch"), other.as_os_str(), OsStr::new(&tip)])?;
        // From the checkout on the copy changes: any error returns it to
        // main, clean, and the error goes out as it is.
        match peek_into(&dir, &other, &tip, at.is_none()) {
            Err(e) => {
                let _ = git(&dir, &["checkout", "--force", "main"]);
                let _ = git(&dir, &["clean", "-fd"]);
                Err(e)
            }
            Ok(start) => Ok(Peeked { start, main }),
        }
    }

    /// After the work ahead: commits what is uncommitted in the agent's
    /// copy as "half done"; when HEAD is not `start`, saves it as
    /// `refs/ahead/<id>` in that copy and returns the [`Kept`] of the work,
    /// None when nothing changed. Then the copy goes back to main as hide
    /// does — also when something before it failed — at the commit main had
    /// before peek, whatever the work ahead did to the branch: what it
    /// committed is saved under `refs/ahead/<id>`.
    pub fn keep(
        &self,
        agent: Agent,
        id: usize,
        peeked: &Peeked,
    ) -> Result<Option<Kept>, String> {
        let dir = self.copy(agent);
        let kept = keep_work(id, &peeked.start, &dir, "ahead");
        // The copy goes back to main at the commit main had before peek,
        // whatever keep_work did, as hide does.
        let hidden = back_to_main(&dir, &peeked.main);
        match (kept, hidden) {
            (Ok(kept), Ok(())) => Ok(kept),
            (Err(e), _) => Err(e),
            (_, Err(e)) => Err(format!("the copy did not go back to main: {e}")),
        }
    }

    /// After an early write: as [`Hands::keep`], but the work of the piece
    /// is saved under `refs/early/<id>`, the ref of the early write, and
    /// the copy goes back to main whatever happened.
    pub fn keep_early(
        &self,
        agent: Agent,
        id: usize,
        peeked: &Peeked,
    ) -> Result<Option<Kept>, String> {
        let dir = self.copy(agent);
        let kept = keep_work(id, &peeked.start, &dir, "early");
        let hidden = back_to_main(&dir, &peeked.main);
        match (kept, hidden) {
            (Ok(kept), Ok(())) => Ok(kept),
            (Err(e), _) => Err(e),
            (_, Err(e)) => Err(format!("the copy did not go back to main: {e}")),
        }
    }

    /// The early commits of an early write on top of the line: cherry-pick
    /// `start..tip` on the branch main of the agent's copy, with
    /// `--allow-empty --keep-redundant-commits`, the way join_parts does: a
    /// commit whose change is already in main does not stop the pick as
    /// empty. Ok(None) when the pick is clean; Ok(Some(files)) when it
    /// conflicted — the files it named, the pick aborted, the line left on
    /// top of main; Err when the pick broke in a way the abort cannot cover.
    pub fn pick_early(
        &self,
        agent: Agent,
        start: &str,
        tip: &str,
    ) -> Result<Option<Vec<String>>, String> {
        let dir = self.copy(agent);
        let range = format!("{start}..{tip}");
        let args: Vec<String> = vec![
            "cherry-pick".to_string(),
            "--allow-empty".to_string(),
            "--keep-redundant-commits".to_string(),
            range,
        ];
        let out = run(&dir, &args)?;
        if out.status.success() {
            return Ok(None);
        }
        let files = git(&dir, &["diff", "--name-only", "--diff-filter=U"])?;
        let files: Vec<String> = files
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        let _ = run(&dir, &["cherry-pick", "--abort"]);
        if files.is_empty() {
            return Err(fail_text(&args, &out));
        }
        Ok(Some(files))
    }

    /// Before a write whose piece the other agent worked ahead on: fetch
    /// what its work ahead kept — `refs/ahead/<id>` of the other copy —
    /// into this copy, so the commits exist there. Nothing is applied: the
    /// commits are only fetched, and the worker decides what to take of
    /// them.
    pub fn fetch_ahead(&self, agent: Agent, id: usize) -> Result<(), String> {
        let dir = self.copy(agent);
        let other = self.copy(agent.other());
        let name = format!("refs/ahead/{id}");
        git(&dir, &[OsStr::new("fetch"), other.as_os_str(), OsStr::new(&name)])
            .map(|_| ())
    }

    /// After a session that died: abort a rebase or cherry-pick in
    /// progress, forced checkout of main, `git reset --hard <commit>`,
    /// `git clean -fd`. The line is left as it was at `commit`.
    pub fn reset(&self, agent: Agent, commit: &str) -> Result<(), String> {
        let dir = self.copy(agent);
        if rebase_in_progress(&dir) {
            let _ = run(&dir, &["rebase", "--abort"]);
        }
        if cherry_pick_in_progress(&dir) {
            let _ = run(&dir, &["cherry-pick", "--abort"]);
        }
        git(&dir, &["checkout", "--force", "main"])?;
        git(&dir, &["reset", "--hard", commit])?;
        git(&dir, &["clean", "-fd"])?;
        Ok(())
    }

    /// Joins the commits of every part, in order, and runs the checks once:
    ///
    /// 1. In the join copy: fetch origin main, forced detached checkout of
    ///    it, `git clean -fd`.
    /// 2. For each part: fetch its tip — the last commit the caller counted —
    ///    from its agent's copy and collect the first `commits` of the
    ///    `open` commits that end there, oldest first. The fetch works even
    ///    after a rebase left tip off the branch. The picks of every part go
    ///    into one cherry-pick, in part order. On a conflict note the files,
    ///    abort and return [`Joined::Conflict`]; every failure path aborts
    ///    the cherry-pick. `--allow-empty --keep-redundant-commits` keep a
    ///    commit whose change is already in main from stopping the pick as
    ///    empty.
    /// 3. Run the checks the change needs, in order, their output appended
    ///    to home/join.log. The change is the files the join changes against
    ///    main: a check with paths runs only when one of those files is its
    ///    path or inside it, a check with none always runs, and when a
    ///    changed file is in the paths of no check every check runs, save a
    ///    `.md` file, which runs no test. Each
    ///    check that runs reports to `report` — its index and whether it
    ///    passed. The first that fails stops with [`Joined::Red`], with the
    ///    last 4000 characters. A check that passes `limit` is Red too: it
    ///    runs in its own process group, which is killed with
    ///    `kill -KILL -- -<pid>`.
    /// 4. The main repo must be on branch main with no uncommitted changes
    ///    in tracked files, else [`Joined::Blocked`]. Then fetch the joined
    ///    commit from the join copy and `git merge --ff-only`. If main
    ///    moved while the checks ran, start again from step 1 once; the
    ///    second time, Blocked.
    /// 5. [`Joined::Done`].
    ///
    /// The main repo changes only in step 4. Nothing is pushed.
    pub fn join_parts(
        &self,
        parts: &[Part],
        checks: &[Check],
        limit: Duration,
        report: &dyn Fn(usize, bool),
    ) -> Result<Joined, String> {
        let join_dir = self.home.join("join");
        let log = self.home.join("join.log");
        let mut attempt = 0;
        loop {
            // 1. The join copy sits on what origin main has now.
            git(&join_dir, &["fetch", "origin", "main"])?;
            let base = git(&join_dir, &["rev-parse", "FETCH_HEAD"])?.trim().to_string();
            git(&join_dir, &["checkout", "--detach", "--force", &base])?;
            git(&join_dir, &["clean", "-fd"])?;
            // 2. Collect the commits of every part, in part order, oldest
            // first. The fetch reads each tip itself, never the end of the
            // agent's branch main, that agent may have committed since the
            // count.
            let mut picks: Vec<String> = Vec::new();
            for part in parts {
                let agent_dir = self.copy(part.agent);
                git(
                    &join_dir,
                    &[
                        OsStr::new("fetch"),
                        agent_dir.as_os_str(),
                        OsStr::new(&part.tip),
                    ],
                )?;
                if part.open > 0 && part.commits > 0 {
                    let list = git(
                        &join_dir,
                        &[
                            "rev-list",
                            "--reverse",
                            "--max-count",
                            &part.open.to_string(),
                            &part.tip,
                        ],
                    )?;
                    picks.extend(
                        list.lines()
                            .map(|l| l.trim().to_string())
                            .filter(|l| !l.is_empty())
                            .take(part.commits),
                    );
                }
            }
            if !picks.is_empty() {
                let mut args: Vec<String> = vec![
                    "cherry-pick".to_string(),
                    "--allow-empty".to_string(),
                    "--keep-redundant-commits".to_string(),
                ];
                args.extend(picks.iter().cloned());
                let out = run(&join_dir, &args)?;
                if !out.status.success() {
                    let files =
                        git(&join_dir, &["diff", "--name-only", "--diff-filter=U"])?;
                    let files: Vec<String> = files
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect();
                    // Every failure path aborts the cherry-pick: no state
                    // is left behind for the next join.
                    let _ = run(&join_dir, &["cherry-pick", "--abort"]);
                    if files.is_empty() {
                        return Err(fail_text(&args, &out));
                    }
                    return Ok(Joined::Conflict(files));
                }
            }
            let joined = head(&join_dir)?;
            // The files this join changes against main: the diff from what
            // main had at the start of this attempt to the joined head.
            let changed = git(&join_dir, &["diff", "--name-only", &base, &joined])?;
            let changed: Vec<String> = changed
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            // 3. The checks the change needs, in order; the first that fails
            // stops.
            let needed = checks_to_run(checks, &changed);
            for (index, check) in checks.iter().enumerate() {
                if !needed.contains(&index) {
                    continue;
                }
                if check.args.is_empty() {
                    return Err("a check needs at least its program in args[0]".to_string());
                }
                let from = log_len(&log);
                let passed = run_check(&join_dir, &log, check, limit)?;
                report(index, passed);
                if !passed {
                    let tail = tail_of(&log, from);
                    return Ok(Joined::Red {
                        check: check.clone(),
                        tail,
                    });
                }
            }
            // 4. The main repo takes the join, and only now.
            if let Some(why) = main_repo_blocked(&self.main_repo)? {
                return Ok(Joined::Blocked(why));
            }
            let now = git(&self.main_repo, &["rev-parse", "main"])?.trim().to_string();
            if now != base {
                if attempt == 0 {
                    // Main moved while the checks ran: start again once.
                    attempt += 1;
                    continue;
                }
                return Ok(Joined::Blocked(
                    "main moved while the checks ran, and again".to_string(),
                ));
            }
            git(
                &self.main_repo,
                &[
                    OsStr::new("fetch"),
                    join_dir.as_os_str(),
                    OsStr::new(&joined),
                ],
            )?;
            git(&self.main_repo, &["merge", "--ff-only", "FETCH_HEAD"])?;
            return Ok(Joined::Done);
        }
    }

    /// Joins the first `count` of the `open` commits of one agent's line,
    /// ending at `tip`: a join of one part. See [`Hands::join_parts`].
    pub fn join(
        &self,
        agent: Agent,
        count: usize,
        open: usize,
        tip: &str,
        checks: &[Check],
        limit: Duration,
        report: &dyn Fn(usize, bool),
    ) -> Result<Joined, String> {
        self.join_parts(
            &[Part {
                agent,
                commits: count,
                open,
                tip: tip.to_string(),
            }],
            checks,
            limit,
            report,
        )
    }
}

/// The indices of the checks a join of `changed` files runs, in order: a
/// check with no paths always runs; a check with paths runs only when a
/// changed file is its path or inside one; and when a changed file is in
/// the paths of no check, for safety every check runs, save a `.md` file:
/// notes alone run no test. `go` reuses this for the "after" list of
/// `.dsh-pair.json`, so only `paths` is read.
pub fn checks_to_run(checks: &[Check], changed: &[String]) -> Vec<usize> {
    let covers = |file: &str| {
        checks
            .iter()
            .any(|c| c.paths.iter().any(|p| path_covers(p, file)))
    };
    if changed.iter().any(|f| !covers(f) && !f.ends_with(".md")) {
        return (0..checks.len()).collect();
    }
    (0..checks.len())
        .filter(|&i| {
            checks[i].paths.is_empty()
                || checks[i]
                    .paths
                    .iter()
                    .any(|p| changed.iter().any(|f| path_covers(p, f)))
        })
        .collect()
}

/// True when `file` is `pattern` itself or inside it: "app/" matches
/// "app/src/main.rs", not "apple.txt"; "Cargo.toml" matches "Cargo.toml".
fn path_covers(pattern: &str, file: &str) -> bool {
    if file == pattern {
        return true;
    }
    if pattern.ends_with('/') {
        file.starts_with(pattern)
    } else {
        file.starts_with(&format!("{pattern}/"))
    }
}

/// The folder of one agent inside home.
fn agent_dir(agent: Agent) -> &'static str {
    match agent {
        Agent::A => "a",
        Agent::B => "b",
    }
}

/// What [`Hands::peek`] does after the fetch: the detached checkout of the
/// other's HEAD — or of the commit given, in [`Hands::peek_at`], with no
/// draft — and the copy of what it has not committed, and the draft
/// commit. Any Err here is one that comes once peek started to change the
/// copy: the caller returns the copy to main and gives the Err out.
fn peek_into(dir: &Path, other: &Path, tip: &str, draft: bool) -> Result<String, String> {
    git(dir, &["checkout", "--detach", tip])?;
    if draft {
        // What the other has not committed, as one commit on top: every
        // changed, deleted and new file of its status, binary files too;
        // the ignored ones are not in the status and never come. The status
        // reads with -z, so a name with a space, a quote or an accent comes
        // whole, and a rename carries its old and its new name.
        let status = git(
            &other,
            &["--no-optional-locks", "status", "--porcelain", "-uall", "-z"],
        )?;
        let mut entries = status.split('\0').filter(|e| !e.is_empty());
        while let Some(entry) = entries.next() {
            if entry.len() < 4 {
                continue;
            }
            let x = entry.as_bytes()[0];
            let y = entry.as_bytes()[1];
            let path = &entry[3..];
            if x == b'R' || x == b'C' {
                // A rename or a copy: with -z the new name comes first and the
                // old name next. The new one goes in; the old is gone from the
                // copy.
                if let Some(old) = entries.next() {
                    copy_file(other, dir, path)?;
                    let _ = std::fs::remove_file(dir.join(old));
                }
            } else if x == b'D' || y == b'D' {
                // Deleted in the other copy, in the index or in the working
                // tree: gone here too, when it is here.
                let _ = std::fs::remove_file(dir.join(path));
            } else {
                copy_file(other, dir, path)?;
            }
        }
        // One commit on top, only when there is something.
        let status = git(dir, &["status", "--porcelain"])?;
        if !status.trim().is_empty() {
            git(dir, &["add", "-A"])?;
            git(dir, &["commit", "-qm", "the draft of the other agent"])?;
        }
    }
    head(dir)
}

/// One file of the other's status into the agent's copy. A file that
/// disappears while it is copied is not an error.
fn copy_file(other: &Path, dir: &Path, path: &str) -> Result<(), String> {
    let from = other.join(path);
    let to = dir.join(path);
    match std::fs::read(&from) {
        Ok(bytes) => {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot make {}: {e}", parent.display()))?;
            }
            std::fs::write(&to, bytes).map_err(|e| format!("cannot write {}: {e}", to.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot read {}: {e}", from.display())),
    }
}

/// The copy goes back to main at `main`, the commit branch main had before
/// peek, whatever the work ahead did: when main is checked out it is reset
/// to that commit, else the branch is moved to it and checked out; then
/// `git clean -fd`, as hide does. What the work ahead committed is already
/// saved under `refs/ahead/<id>` by [`keep_work`].
fn back_to_main(dir: &Path, main: &str) -> Result<(), String> {
    let branch = git(dir, &["branch", "--show-current"])?;
    if branch.trim() == "main" {
        git(dir, &["reset", "--hard", main])?;
    } else {
        git(dir, &["branch", "-f", "main", main])?;
        git(dir, &["checkout", "--force", "main"])?;
    }
    git(dir, &["clean", "-fd"])?;
    Ok(())
}

/// What [`Hands::keep`] and [`Hands::keep_early`] do before bringing the
/// copy back to main: the uncommitted goes as one commit "half done"; a
/// HEAD that moved from `start` is saved as `refs/<kind>/<id>` — "ahead" or
/// "early" — and returned as the [`Kept`].
fn keep_work(id: usize, start: &str, dir: &Path, kind: &str) -> Result<Option<Kept>, String> {
    // What the work ahead left uncommitted goes as one commit.
    let status = git(dir, &["status", "--porcelain"])?;
    if !status.trim().is_empty() {
        git(dir, &["add", "-A"])?;
        git(dir, &["commit", "-qm", "half done"])?;
    }
    let tip = head(dir)?;
    if tip == start {
        return Ok(None);
    }
    let name = format!("refs/{kind}/{id}");
    git(dir, &["update-ref", &name, &tip])?;
    let range = format!("{start}..HEAD");
    let count = git(dir, &["rev-list", "--count", &range])?;
    let commits = count
        .trim()
        .parse::<usize>()
        .map_err(|e| format!("git rev-list --count: {e}"))?;
    let log = git(
        dir,
        &["log", "--no-renames", "--name-only", "--pretty=format:", &range],
    )?;
    let mut files = Vec::new();
    for line in log.lines() {
        let file = line.trim();
        if !file.is_empty() && !files.iter().any(|f: &String| f == file) {
            files.push(file.to_string());
        }
    }
    // The subjects of the commits, oldest first; the draft of the other
    // agent is the start itself and is never among them.
    let subjects = git(dir, &["log", "--reverse", "--format=%s", &range])?;
    let subjects = subjects
        .lines()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect();
    Ok(Some(Kept {
        start: start.to_string(),
        tip,
        commits,
        files,
        subjects,
    }))
}

/// A normalized absolute path, so git args never depend on the cwd.
fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path).map_err(|e| format!("cannot make {} absolute: {e}", path.display()))
}

/// The head commit of a repository.
fn head(dir: &Path) -> Result<String, String> {
    git(dir, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string())
}

/// True while a rebase is in progress in `dir`.
fn rebase_in_progress(dir: &Path) -> bool {
    match git(dir, &["rev-parse", "--git-dir"]) {
        Ok(git_dir) => {
            let path = PathBuf::from(git_dir.trim());
            let path = if path.is_absolute() { path } else { dir.join(path) };
            path.join("rebase-merge").exists() || path.join("rebase-apply").exists()
        }
        Err(_) => false,
    }
}

/// True while a cherry-pick is in progress in `dir`.
fn cherry_pick_in_progress(dir: &Path) -> bool {
    match git(dir, &["rev-parse", "--git-dir"]) {
        Ok(git_dir) => {
            let path = PathBuf::from(git_dir.trim());
            let path = if path.is_absolute() { path } else { dir.join(path) };
            path.join("CHERRY_PICK_HEAD").exists()
        }
        Err(_) => false,
    }
}

/// Why the main repo cannot take a join now, if it cannot.
fn main_repo_blocked(main_repo: &Path) -> Result<Option<String>, String> {
    let branch = git(main_repo, &["branch", "--show-current"])?;
    if branch.trim() != "main" {
        return Ok(Some(format!(
            "the main repo is not on branch main: it is on {}",
            branch.trim()
        )));
    }
    let status = git(main_repo, &["status", "--porcelain"])?;
    let changes: Vec<&str> = status
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line.trim())
        .collect();
    if !changes.is_empty() {
        return Ok(Some(format!(
            "the main repo has uncommitted changes in tracked files: {}",
            changes.join(", ")
        )));
    }
    Ok(None)
}

/// Runs one check in the join copy, its output appended to `log`. Ok(true)
/// when it passed, Ok(false) when it failed or was killed past `limit`.
/// The check runs in its own process group, so a check that passes `limit`
/// is killed with the whole group: `kill -KILL -- -<pid>`.
fn run_check(join_dir: &Path, log: &Path, check: &Check, limit: Duration) -> Result<bool, String> {
    let dir = join_dir.join(&check.dir);
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| format!("cannot open {}: {e}", log.display()))?;
    let out = file
        .try_clone()
        .map_err(|e| format!("cannot clone the log file: {e}"))?;
    let err = file
        .try_clone()
        .map_err(|e| format!("cannot clone the log file: {e}"))?;
    let mut child = Command::new(&check.args[0])
        .args(&check.args[1..])
        .current_dir(&dir)
        // A Check has no environment, so the check would inherit every
        // variable of the terminal, keys included: it runs with the
        // scrubbed parent environment instead.
        .env_clear()
        .envs(dsh_exec::target_env(std::env::vars()))
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .process_group(0)
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", check.args[0]))?;
    let pid = child.id();
    let done = Arc::new(AtomicBool::new(false));
    let watcher_done = done.clone();
    let killer = thread::spawn(move || {
        let start = Instant::now();
        loop {
            if watcher_done.load(Ordering::Acquire) {
                return;
            }
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(Duration::from_millis(10)));
        }
        if !watcher_done.load(Ordering::Acquire) {
            // The check passed its limit: kill its whole process group.
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .status();
        }
    });
    let status = child.wait();
    done.store(true, Ordering::Release);
    let _ = killer.join();
    match status {
        Ok(status) => Ok(status.success()),
        Err(e) => Err(format!("cannot wait for the check: {e}")),
    }
}

/// The length of the join log, 0 when it does not exist yet.
fn log_len(log: &Path) -> u64 {
    std::fs::metadata(log).map(|m| m.len()).unwrap_or(0)
}

/// The last 4000 characters of the join log written since `from`.
fn tail_of(log: &Path, from: u64) -> String {
    let mut buf = Vec::new();
    if let Ok(mut file) = std::fs::File::open(log)
        && file.seek(SeekFrom::Start(from)).is_ok()
    {
        let _ = file.read_to_end(&mut buf);
    }
    let text = String::from_utf8_lossy(&buf).into_owned();
    let chars = text.chars().count();
    if chars <= 4000 {
        text
    } else {
        text.chars().skip(chars - 4000).collect()
    }
}

/// Runs git in `dir` with separate arguments, never through a shell. The
/// hooks found in a copy never run — an agent can write there, and that
/// would run outside its sandbox — and no fsmonitor daemon is started.
fn run<A: AsRef<OsStr>>(dir: &Path, args: &[A]) -> Result<Output, String> {
    Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run git in {}: {e}", dir.display()))
}

/// Runs git in `dir`; Ok carries git's stdout, Err carries git's own text.
fn git<A: AsRef<OsStr>>(dir: &Path, args: &[A]) -> Result<String, String> {
    let out = run(dir, args)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(fail_text(args, &out))
    }
}

/// The error text of a failed git run: git's own text, with the command.
fn fail_text<A: AsRef<OsStr>>(args: &[A], out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let text = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("exited with {}", out.status)
    };
    let command: Vec<String> = args
        .iter()
        .map(|a| a.as_ref().to_string_lossy().into_owned())
        .collect();
    format!("git {}: {}", command.join(" "), text)
}