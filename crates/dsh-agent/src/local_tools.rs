//! The real local tools (piece 8 steps 7 and 9): `read`, `bash`, `grep`,
//! `glob`, `edit`, `write` and `read_image`.
//!
//! `read` loads one regular file under the working directory and renders it
//! with [`render_read`]; `bash` runs one command in dsh's sandbox with
//! [`dsh_exec::run`] and renders it with [`render_bash`]; `grep` and `glob`
//! run the packaged ripgrep; `edit` and `write` mutate a text file only
//! after a `read` recorded its version. The working directory is the only
//! writable root. Any failure is text for the model: "Error: {message}".
//!
//! Sandbox escalation (piece 8 step 12): `bash`, `edit` and `write` accept
//! `sandbox_permissions` + `justification`. The call's arguments are
//! validated first, then the [dsh-guard](../dsh_guard/index.html) judge
//! decides the ask: an allow rule runs the call at the requested mode with
//! no user ask, a defer rule puts the ask to the process approver (a
//! terminal when there is one, a deny-all approver otherwise). Every ask is
//! recorded as an [`ApprovalRecord`] the loop logs. A confined `bash` run
//! that the sandbox denies renders dsh's denial marker and hint.
//!
//! Known gaps:
//! - no background jobs: dsh moves a timed-out command to the background,
//!   this kills it with the scope.
//! - approvals reach a terminal or fail closed; there is no RPC answerer
//!   chain like dsh's, and `read`/`grep`/`glob` advertise no escalation
//!   fields (their schemas carry no `sandbox_permissions`).
//! - `edit`/`write` containment is a self-check against the working
//!   directory, not an OS sandbox, and writes are direct, not staged
//!   publishes.
//! - an oversized `glob` result reports it could not be saved; dsh spills
//!   the complete result to a file the model can read back. An oversized
//!   `grep` result saves the complete matches to a private (0600) file under
//!   the system temp directory and reports the path, as dsh's spill does;
//!   when that save fails the result keeps the could-not-be-saved footer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::agent_loop::{
    ApprovalAskInfo, ApprovalMoment, ApprovalOutcome, ApprovalRecord, DecidedBy,
    INTERRUPTED_STARTED, ToolOutcome, Tools,
};
use crate::approval::{Approver, AskOutcome};
use crate::bash_output::{BashResult, Exit, Stream, render_bash};
use crate::escalation;
use crate::forget::FOLD_NOTE_START;
use crate::jobs::{JobExit, JobRegistry};
use crate::read_output::render_read;
use crate::repeat_notice::{RepeatRuns, test_key};
use crate::search_notice;
use crate::ToolCall;

/// The default wall-clock budget for one `bash` command.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// The maximum wall-clock budget for one `bash` command.
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Only this many leading bytes are checked for a NUL (a binary file).
const NUL_CHECK_BYTES: usize = 8192;
/// The cap on one `read_image` file: at most 20 MB.
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// The wall-clock budget for one ripgrep search, as in dsh.
const SEARCH_TIMEOUT_MS: u64 = 30_000;
/// How often a running search is polled for completion.
const SEARCH_POLL: Duration = Duration::from_millis(20);
/// The cap on flat matches one `grep` call keeps inline (dsh's cap).
const GREP_MAX_MATCHES: usize = 250;
/// The cap on one matched-line preview, in bytes (dsh's cap).
const GREP_MAX_LINE_BYTES: usize = 2_000;
/// The cap on paths one `glob` call lists (dsh's cap).
const GLOB_MAX_RESULTS: usize = 100;
/// The prefix of the private directory that holds one saved grep result
/// (dsh's spill root prefix).
const SPILL_DIR_PREFIX: &str = "dsh-spill-";
/// The file name of one saved complete grep result (dsh's suggested name).
const GREP_SPILL_NAME: &str = "grep-results.txt";
/// The retrieval hint that follows a saved grep result's locator, exactly as
/// dsh's spill reference carries it.
const GREP_SPILL_RETRIEVAL_HINT: &str =
    "Use read with offset/limit, or grep this path to search within it.";
/// The footer dsh's grep tool shows when the complete result could not be
/// saved.
const GREP_SPILL_FAILED: &str =
    "The complete result could not be saved; narrow pattern, path, or include to see more.";
/// The version-control directories `glob` results never include.
const GLOB_VCS_EXCLUDES: [&str; 6] = [".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];
/// The note appended when ripgrep reported an error for part of a search.
const PARTIAL_SEARCH_NOTE: &str =
    "(Incomplete result: ripgrep reported an error for part of this search, so some results are missing.)";

/// The local tools: one working directory is the only writable root, and
/// every command runs in dsh's scrubbed target environment.
pub struct LocalTools {
    cwd: PathBuf,
    /// The canonical working directory; `edit`/`write` stay inside it.
    cwd_real: PathBuf,
    env: Vec<(String, String)>,
    /// The version of every file a successful `read` (or `edit`/`write`)
    /// has seen, keyed by its real path; `edit`/`write` require a match.
    observed: HashMap<PathBuf, String>,
    /// The escalation answerer (piece 8 step 12): a terminal approver when
    /// stdin and stderr are both terminals, a deny-all approver otherwise.
    /// The tests inject their own.
    approver: Box<dyn Approver>,
    /// False when the approver cannot reach a user (the deny-all approver):
    /// a deferred ask then fails closed with the `unavailable` outcome.
    approver_reaches_user: bool,
    /// $HOME, which the guard judge's path rules are judged against.
    home_dir: String,
    /// The session's interrupt flag (piece 10 step 1), when this tool set
    /// belongs to a `serve` session: a running `bash` command polls it and
    /// the scope is killed when it is set. `None` for the exec runs and the
    /// tests, which never interrupt.
    interrupted: Option<Arc<AtomicBool>>,
    /// The session's job registry (piece: background commands), when the
    /// composition has one: `run_in_background` starts the command there and
    /// the job tools read it. `None` for the tool sets that compose without
    /// a session — the rejection text stays dsh-rs's own.
    jobs: Option<Rc<RefCell<JobRegistry>>>,
    /// The folder `read_image` copies images into; `None` uses the
    /// home-folder default of `images.rs`. The tests inject their own, so
    /// they never touch the real images folder.
    images_dir: Option<PathBuf>,
    /// The protected folder (`dsh-rs serve --protect DIR`, the two-agent
    /// run): an escalated call that points into it is refused before the
    /// guard judge — not judged, not sent to the user, not run. `None`
    /// changes nothing.
    protect_dir: Option<PathBuf>,
    /// The kinds of system change (NVIDIA driver, kernel) this session has
    /// already refused once: the first escalated `bash` call of a kind is
    /// not run, not judged and not sent to the user — it returns the
    /// warning and the search instruction as an error. A later call of the
    /// same kind goes on as today.
    system_changes_seen: Vec<dsh_guard::driver::SystemChange>,
    /// The session's repeat counter for the bash results: one
    /// [`RepeatRuns`] per session, shared by every turn's tool set, so the
    /// count of failed runs of a test key counts across turns. The exec
    /// runs and the tests hold a fresh one; `serve` clones the session's.
    repeat_runs: Rc<RefCell<RepeatRuns>>,
}

/// A validated `bash` call: everything the run needs after validation,
/// so an escalation ask happens between the two and never re-parses.
struct BashPlan {
    command: String,
    cwd: PathBuf,
    timeout_ms: u64,
    /// `run_in_background: true` (piece: background commands): the command
    /// starts as a job without the call waiting on it.
    background: bool,
}

/// A validated `edit` call: the file and replacement arguments, with
/// the display and real path resolved. Containment is NOT part of
/// validation: a granted escalation runs outside the working directory
/// (piece 8 step 12), so the check happens at apply time.
struct EditPlan {
    shown: String,
    real: PathBuf,
    old_string: String,
    new_string: String,
    replace_all: bool,
}

/// How the target file stands against this session's read record when
/// `edit` starts (2026-12-23). `Fresh` keeps every rule and message of
/// dsh; `NotRead` and `Changed` only go through when old_string occurs
/// exactly once — an exact, unique match is proof enough — and the file
/// is not added to `observed`, so `write` keeps refusing it until a full
/// read.
#[derive(Clone, Copy, PartialEq)]
enum ReadCase {
    /// Read in this session, version unchanged since.
    Fresh,
    /// Never read in this session.
    NotRead,
    /// Read, but the file changed since (or it no longer exists).
    Changed,
}

/// A validated `write` call: the file and content arguments, with the
/// display and real path resolved. As with `edit`, containment happens
/// at apply time, not here: a granted escalation runs outside the
/// working directory (piece 8 step 12).
struct WritePlan {
    shown: String,
    real: PathBuf,
    content: String,
}

impl LocalTools {
    /// The tools of a live run: the working directory is the only writable
    /// root, and the escalation approver is picked by the process's
    /// terminals (piece 8 step 12).
    pub fn new(cwd: PathBuf) -> Self {
        let reaches_user = crate::approval::terminal_available();
        let approver: Box<dyn Approver> = if reaches_user {
            Box::new(crate::approval::TerminalApprover)
        } else {
            Box::new(crate::approval::DenyAllApprover)
        };
        Self::with_approver(cwd, approver, reaches_user)
    }

    /// With an injected approver, as the escalation tests do; an approver
    /// that answers counts as the user deciding.
    pub fn with_scripted_approver(cwd: PathBuf, approver: Box<dyn Approver>) -> Self {
        Self::with_approver(cwd, approver, true)
    }

    /// With the deny-all approver, as when no terminal is available: a
    /// deferred ask fails closed with the `unavailable` outcome.
    pub fn with_deny_all_approver(cwd: PathBuf) -> Self {
        Self::with_approver(cwd, Box::new(crate::approval::DenyAllApprover), false)
    }

    /// With a custom approver (piece 8 step 13: `serve` puts the wire
    /// approver here); `reaches_user` says whether the approver can ask the
    /// user, which decides the outcome text of a failed ask.
    pub fn with_approver(cwd: PathBuf, approver: Box<dyn Approver>, reaches_user: bool) -> Self {
        let cwd_real = cwd.canonicalize().unwrap_or_else(|_| cwd.clone());
        Self {
            cwd,
            cwd_real,
            env: dsh_exec::target_env(std::env::vars()),
            observed: HashMap::new(),
            approver,
            approver_reaches_user: reaches_user,
            home_dir: std::env::var("HOME").unwrap_or_default(),
            interrupted: None,
            jobs: None,
            images_dir: None,
            protect_dir: None,
            system_changes_seen: Vec::new(),
            repeat_runs: Rc::new(RefCell::new(RepeatRuns::default())),
        }
    }

    /// With the session's interrupt flag (piece 10 step 1): a running `bash`
    /// command polls it and its scope is killed when `session/interrupt`
    /// raises it. The flag is shared with the loop and the live model, so
    /// this clones the `Arc` the session holds.
    pub fn with_interrupt_flag(mut self, interrupted: Arc<AtomicBool>) -> Self {
        self.interrupted = Some(interrupted);
        self
    }

    /// With an injected `$HOME`, as the tilde tests do: a leading `~` in a
    /// file tool path expands to it, and the guard judge's home rules are
    /// judged against it.
    pub fn with_home_dir(mut self, home: String) -> Self {
        self.home_dir = home;
        self
    }

    /// With the session's job registry (piece: background commands): every
    /// `bash` call registers its process there, `run_in_background` starts
    /// the command without waiting, and the three job tools read the session's
    /// jobs. The registry is shared the way the interrupt flag is: this
    /// clones the `Rc` the session holds.
    pub fn with_jobs(mut self, jobs: Rc<RefCell<JobRegistry>>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// With the folder `read_image` copies images into, as the tests do:
    /// they never touch the real `~/.local/share/dsh-rs/images`.
    pub fn with_images_dir(mut self, dir: PathBuf) -> Self {
        self.images_dir = Some(dir);
        self
    }

    /// With the protected folder (the two-agent run's `--protect DIR`): an
    /// escalated call that points into it is refused before the guard
    /// judge. See the field.
    pub fn with_protect_dir(mut self, dir: PathBuf) -> Self {
        self.protect_dir = Some(dir);
        self
    }

    /// With the session's repeat counter (`serve` clones the session's
    /// `RepeatRuns` here): the count of failed runs of a test key lives with
    /// the session, not with a turn, so a compaction or a second turn keeps
    /// counting. The tests and the exec runs keep the fresh one.
    pub fn with_repeat_runs(mut self, runs: Rc<RefCell<RepeatRuns>>) -> Self {
        self.repeat_runs = runs;
        self
    }

    /// The 2026-12-21 audit: the read tool got "~/biblioteca/src/library_server.py"
    /// and looked for "<cwd>/~/biblioteca/...". A path that is exactly "~" or
    /// starts with "~/" means the home folder: it expands to [`Self::home_dir`]
    /// before anything else, so the sandbox and approval rules see the
    /// expanded path. "~user" and a "~" in the middle stay as they are.
    fn expand_tilde(&self, path: &str) -> String {
        if path == "~" {
            return self.home_dir.clone();
        }
        if let Some(rest) = path.strip_prefix("~/") {
            return format!("{}/{rest}", self.home_dir.trim_end_matches('/'));
        }
        path.to_string()
    }

    fn read(&mut self, arguments: &str) -> (String, bool) {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let file_path = match args.get("file_path") {
            None => {
                return (
                    "Error: invalid arguments: missing required property \"file_path\""
                        .to_string(),
                    true,
                )
            }
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return (
                        "Error: invalid arguments: file_path must be a non-empty string"
                            .to_string(),
                        true,
                    )
                }
            },
        };
        // The 2026-12-21 audit: a leading "~" means the home folder, and it
        // expands before anything else sees the path.
        let file_path = self.expand_tilde(file_path);
        let mut offset = None;
        if let Some(value) = args.get("offset") {
            match value.as_u64().filter(|n| *n >= 1) {
                Some(n) => offset = Some(n as usize),
                None => {
                    return (
                        "Error: invalid arguments: offset must be a positive integer".to_string(),
                        true,
                    )
                }
            }
        }
        let mut limit = None;
        if let Some(value) = args.get("limit") {
            match value.as_u64().filter(|n| *n >= 1) {
                Some(n) => limit = Some(n as usize),
                None => {
                    return (
                        "Error: invalid arguments: limit must be a positive integer".to_string(),
                        true,
                    )
                }
            }
        }
        let joined = self.cwd.join(file_path);
        let display = joined.to_string_lossy().into_owned();
        let data = match read_body(&joined) {
            Ok(data) => data,
            Err(why) => return (format!("Error: cannot read \"{display}\": {why}"), true),
        };
        let head = &data[..data.len().min(NUL_CHECK_BYTES)];
        if head.contains(&0) {
            return (format!("Error: cannot read \"{display}\": binary file"), true);
        }
        let mut text = match String::from_utf8(data) {
            Ok(text) => text,
            Err(_) => {
                return (
                    format!("Error: cannot read \"{display}\": invalid UTF-8 text"),
                    true,
                )
            }
        };
        if let Some(stripped) = text.strip_prefix('\u{feff}') {
            text = stripped.to_string();
        }
        // A successful read records the file's version, as dsh does: a
        // later `edit`/`write` must match it or the file must be read again.
        let real_path = joined.canonicalize().unwrap_or_else(|_| joined.clone());
        if let Ok(metadata) = fs::metadata(&joined) {
            self.observed.insert(real_path.clone(), version_of(&metadata));
        }
        let real = real_path.to_string_lossy().into_owned();
        match render_read(&real, &display, &text, offset, limit) {
            Ok(rendered) => (rendered, false),
            Err(error) => (format!("Error: {error}"), true),
        }
    }

    /// `read_image`: one image file becomes an image for the model. The
    /// `file_path` validates, expands and joins exactly as `read` does, and
    /// the file must be a regular file of at most [`MAX_IMAGE_BYTES`] whose
    /// first bytes — never its name — say PNG, JPEG, WebP or GIF. Its bytes
    /// go to the images folder under the content hash's name, so the same
    /// picture is stored once, and the result is the two lines
    /// [`crate::images::expand_images`] turns into an `image_url` part.
    fn read_image(&mut self, arguments: &str) -> (String, bool) {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let file_path = match args.get("file_path") {
            None => return (missing_property("file_path"), true),
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return (
                        "Error: invalid arguments: file_path must be a non-empty string"
                            .to_string(),
                        true,
                    )
                }
            },
        };
        // The same expansion and join as `read`: a leading "~" is the home
        // folder, and everything else joins the working directory.
        let file_path = self.expand_tilde(file_path);
        let joined = self.cwd.join(file_path);
        let display = joined.to_string_lossy().into_owned();
        let data = match read_body(&joined) {
            Ok(data) => data,
            Err(why) => return (format!("Error: cannot read \"{display}\": {why}"), true),
        };
        if data.len() > MAX_IMAGE_BYTES {
            return (
                format!("Error: cannot read \"{display}\": image larger than 20 MB"),
                true,
            );
        }
        let Some(ext) = image_format(&data) else {
            return (
                format!("Error: cannot read \"{display}\": not a PNG, JPEG, WebP or GIF image"),
                true,
            );
        };
        let Some(dir) = self.images_dir.clone().or_else(crate::images::images_dir) else {
            return (
                format!("Error: cannot read \"{display}\": the images folder is unavailable (no home directory)"),
                true,
            );
        };
        let name = match crate::images::store_image(&dir, &data, ext) {
            Ok(name) => name,
            Err(error) => return (format!("Error: cannot read \"{display}\": {error}"), true),
        };
        let size_kb = data.len().div_ceil(1024);
        (format!("Image read: {display} ({size_kb} KB)\n[image: {name}]"), false)
    }

    /// `bash`: validate the arguments exactly as before. The old
    /// `sandbox_permissions is not available` rejection is gone: the
    /// argument now rides [`escalation::resolve`] (piece 8 step 12).
    fn bash_validate(&self, args: &Value) -> Result<BashPlan, String> {
        let command = match args.get("command").and_then(Value::as_str) {
            Some(command) if !command.trim().is_empty() => command.to_string(),
            _ => {
                return Err(
                    "Error: invalid arguments: invalid command: expected a non-empty string"
                        .to_string(),
                )
            }
        };
        let _description = match args.get("description").and_then(Value::as_str).map(str::trim) {
            Some(description) if !description.is_empty() => description,
            _ => {
                return Err(
                    "Error: invalid arguments: invalid description: expected a non-empty string"
                        .to_string(),
                )
            }
        };
        let timeout_ms = match args.get("timeoutMs") {
            None => DEFAULT_TIMEOUT_MS,
            Some(value) => {
                let shown = value.to_string();
                match value.as_u64() {
                    Some(0) | None => {
                        return Err(format!(
                            "Error: invalid arguments: invalid timeoutMs: expected a positive number, got {shown}"
                        ))
                    }
                    // Above the maximum is lowered to the maximum, as in
                    // dsh (bash-local caps request.timeoutMs at
                    // maxTimeoutMs, 600000 by default), not an error.
                    Some(ms) => ms.min(MAX_TIMEOUT_MS),
                }
            }
        };
        // `run_in_background` (piece: background commands): dsh checks the
        // flag strictly (`=== true`); a composition without a job registry
        // keeps dsh-rs's own rejection, with one the call starts a job.
        let background = args
            .get("run_in_background")
            .is_some_and(|value| value == &Value::Bool(true));
        if background && self.jobs.is_none() {
            return Err(
                "Error: invalid arguments: run_in_background is not available in dsh-rs yet"
                    .to_string(),
            );
        }
        let cwd = match args.get("workdir") {
            None => self.cwd.clone(),
            Some(value) => match value.as_str() {
                Some(dir) if !dir.trim().is_empty() => {
                    // The 2026-12-27 bug: "workdir" was read but never
                    // expanded, so "~/dsh-rs" joined the session folder and
                    // the spawn failed blaming systemd-run. "~" means the
                    // home folder, as in the file tools (see `expand_tilde`).
                    let dir = self.expand_tilde(dir);
                    let dir = Path::new(&dir);
                    let resolved = if dir.is_absolute() {
                        dir.to_path_buf()
                    } else {
                        self.cwd.join(dir)
                    };
                    // A given workdir must be a directory: the error names
                    // the resolved path, before anything is spawned.
                    if !resolved.is_dir() {
                        return Err(format!(
                            "Error: workdir is not a directory: {}",
                            resolved.display()
                        ));
                    }
                    resolved
                }
                _ => {
                    return Err(
                        "Error: invalid arguments: invalid workdir: expected a non-empty string"
                            .to_string(),
                    )
                }
            },
        };
        Ok(BashPlan {
            command,
            cwd,
            timeout_ms,
            background,
        })
    }

    /// `bash`: run the validated command and render the result. `confined`
    /// false is the granted danger-full-access escalation (piece 8 step 12):
    /// the systemd scope, the timeout and the output capture stay, the bwrap
    /// profile is lifted. A confined run the sandbox denies renders dsh's
    /// denial marker and the escalation hint.
    ///
    /// With a job registry (piece: background commands) every call is a job
    /// (dsh's `waitOnJob`): `run_in_background` starts it without waiting, a
    /// foreground call that outlives its timeout is promoted, and one that
    /// settles inside the timeout leaves the registry silently.
    fn bash_apply(
        &self,
        plan: &BashPlan,
        confined: bool,
        call_id: &str,
    ) -> (String, bool) {
        if let Some(jobs) = &self.jobs {
            if plan.background {
                return self.bash_background(plan, confined, call_id, jobs);
            }
            return self.bash_job_wait(plan, confined, call_id, jobs);
        }
        self.bash_foreground(plan, confined)
    }

    /// The exec spec a `bash` call runs under: the same sandbox, environment
    /// and working directory for the foreground, background and promoted
    /// paths.
    fn exec_spec(&self, plan: &BashPlan, confined: bool) -> dsh_exec::ExecSpec {
        dsh_exec::ExecSpec {
            command: plan.command.clone(),
            cwd: plan.cwd.clone(),
            writable_roots: vec![self.cwd.clone()],
            env: self.env.clone(),
            timeout: Duration::from_millis(plan.timeout_ms),
            confined,
        }
    }

    /// The foreground run without a registry: the executor's own deadline
    /// kills the command, exactly as before the jobs piece.
    fn bash_foreground(&self, plan: &BashPlan, confined: bool) -> (String, bool) {
        let spec = self.exec_spec(plan, confined);
        let started = Instant::now();
        let result = match self.interrupted.as_ref() {
            // Piece 10 step 1: with the session's interrupt flag, a running
            // command polls it and its scope is killed when it is raised.
            Some(flag) => dsh_exec::run_interruptible(&spec, flag),
            None => dsh_exec::run(&spec),
        };
        let result = match result {
            Ok(result) => result,
            Err(message) => return (format!("Error: {message}"), true),
        };
        if result.interrupted {
            // dsh's started-interrupted text (repair.ts); dsh marks these
            // results as errors, and the loop's post-call check closes the
            // turn with it.
            return (INTERRUPTED_STARTED.to_string(), true);
        }
        let out_spill = result
            .stdout
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let err_spill = result
            .stderr
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let signal = result.signal.map(signal_name);
        let exit = if let Some(name) = &signal {
            Exit::Signal(name)
        } else {
            match result.exit_code {
                Some(code) => Exit::Code(code),
                None => Exit::Code(0),
            }
        };
        // dsh's denial detection (piece 8 step 12): a confined run that
        // exited non-zero with the kernel's read-only refusal on stderr. An
        // unconfined run is never denied — the sandbox has no facts about
        // it — and a zero exit is never a denial.
        let denied_mode = if confined && denial_detected(&result) {
            Some(escalation::EFFECTIVE_MODE)
        } else {
            None
        };
        // Whether the call settled for the notice: a zero exit, or exit 1
        // from a search that found nothing. Any other exit carries no line.
        let noticed = matches!(exit, Exit::Code(0) | Exit::Code(1));
        // The exit code the repeat notice sees, taken before `exit` rides
        // into the render: `Exit::Code` only, since a pipe often hides the
        // exit code and a signal carries none.
        let repeat_code = match &exit {
            Exit::Code(code) => Some(*code),
            Exit::Signal(_) => None,
        };
        let mut text = render_bash(&BashResult {
            stdout: Stream {
                text: &result.stdout.text,
                truncated: result.stdout.truncated,
                spill_path: out_spill.as_deref(),
            },
            stderr: Stream {
                text: &result.stderr.text,
                truncated: result.stderr.truncated,
                spill_path: err_spill.as_deref(),
            },
            exit,
            timed_out_ms: if result.timed_out {
                Some(plan.timeout_ms)
            } else {
                None
            },
            stopped: None,
            denied_mode,
        });
        // The slow-search notice: a call that ran only recursive searches
        // joined by quick programs for 10 s or more carries one last line.
        // A call that failed for another reason, timed out or was denied
        // never does.
        if noticed
            && !result.timed_out
            && denied_mode.is_none()
            && let Some(line) = search_notice::slow_search_notice(&plan.command, started.elapsed())
        {
            search_notice::append_notice(&mut text, &line);
        }
        // The repeat notice: a test command whose key repeats carries the
        // line at the 5th failed run in a row and every 5th after, on every
        // settled result whatever the exit code; a run that passed puts the
        // key back to 0.
        if let Some(key) = test_key(&plan.command) {
            if let Some(failed) = run_outcome(&text, repeat_code)
                && let Some(line) = self.repeat_runs.borrow_mut().note(&key, failed)
            {
                search_notice::append_notice(&mut text, &line);
            }
        }
        // A ran call is never an error, whatever it printed: non-zero exits
        // and sandbox denials are reported, not errored (dsh's rule).
        (text, false)
    }

    /// `run_in_background` (piece: background commands): the same sandbox as
    /// a foreground call, started without waiting; the call answers dsh's
    /// started text with the job id (tool-bash `index.ts`). The flag check is
    /// dsh's pre-start abort check.
    fn bash_background(
        &self,
        plan: &BashPlan,
        confined: bool,
        call_id: &str,
        jobs: &Rc<RefCell<JobRegistry>>,
    ) -> (String, bool) {
        if let Some(flag) = &self.interrupted && flag.load(Ordering::SeqCst) {
            return (INTERRUPTED_STARTED.to_string(), true);
        }
        let spec = self.exec_spec(plan, confined);
        let process = match dsh_exec::spawn_background(&spec) {
            Ok(process) => process,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let mut jobs = jobs.borrow_mut();
        jobs.sweep();
        match jobs.start(
            Box::new(process),
            plan.command.clone(),
            Some((call_id.to_string(), call_id.to_string())),
            confined,
        ) {
            Ok(id) => (format!("started background job {id}"), false),
            // The cap refusal is the call's error text, as in dsh.
            Err(message) => (format!("Error: {message}"), true),
        }
    }

    /// A foreground call with a registry (piece: background commands): dsh
    /// registers the call's process as a job and waits on it (tool-bash
    /// `waitOnJob`). Settled inside the timeout: the record leaves silently
    /// and the result renders from the process. Timed out: the job keeps
    /// running and the call answers the promoted text. Interrupted: the job
    /// is killed on the call's account (`tool call aborted`) and the call
    /// answers dsh's started-interrupted text.
    fn bash_job_wait(
        &self,
        plan: &BashPlan,
        confined: bool,
        call_id: &str,
        jobs: &Rc<RefCell<JobRegistry>>,
    ) -> (String, bool) {
        let spec = self.exec_spec(plan, confined);
        let process = match dsh_exec::spawn_background(&spec) {
            Ok(process) => process,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let mut jobs = jobs.borrow_mut();
        jobs.sweep();
        let id = match jobs.start(
            Box::new(process),
            plan.command.clone(),
            Some((call_id.to_string(), call_id.to_string())),
            confined,
        ) {
            Ok(id) => id,
            // Admission refused at the start (the cap): dsh runs the command
            // under the deadline kill instead; the composition's warn is the
            // logger's, which dsh-rs does not carry at this level.
            Err(_refused) => return self.bash_foreground(plan, confined),
        };
        let started = Instant::now();
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
        loop {
            jobs.sweep();
            if let Some(exit) = jobs.peek_exit(&id) {
                // Settled inside the call's timeout: the model never saw the
                // id, so the record leaves with this result.
                let (out, err) = jobs.capture_pair(&id);
                jobs.remove(&id);
                let text = self.render_job_result(plan, confined, &out, &err, &exit, started.elapsed());
                return (text, false);
            }
            if let Some(flag) = &self.interrupted && flag.load(Ordering::SeqCst) {
                // dsh's stop('tool call aborted'): kill, wait for the
                // settlement, then the record leaves.
                let _ = jobs.kill(&id, Some("tool call aborted".to_string()));
                let kill_deadline = Instant::now() + Duration::from_secs(8);
                loop {
                    jobs.sweep();
                    if jobs.peek_exit(&id).is_some() || Instant::now() >= kill_deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                jobs.remove(&id);
                return (INTERRUPTED_STARTED.to_string(), true);
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        // The wait timed out: the job keeps running. One consuming read seeds
        // the result with the output so far, so `job_output` continues exactly
        // where this result stops (dsh's promote).
        let output = crate::jobs::promoted_output(&mut jobs, &id);
        let text = crate::jobs::render_promoted(&output, plan.timeout_ms, &id);
        (text, false)
    }

    /// Render a foreground job's settled result: the kept tails of the
    /// streams, the exit classification and the sandbox denial notes, the
    /// same shape [`Self::bash_foreground`] renders from the executor's
    /// result. A job that settled inside the call's timeout never timed out.
    /// `took` is the wall-clock the call waited; it feeds the slow-search
    /// notice.
    fn render_job_result(
        &self,
        plan: &BashPlan,
        confined: bool,
        out: &crate::jobs::JobCapture,
        err: &crate::jobs::JobCapture,
        exit: &JobExit,
        took: Duration,
    ) -> String {
        let out_spill = out
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let err_spill = err
            .spill_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let signal = exit.signal.map(signal_name);
        let denied_mode = if confined
            && exit.code.is_some_and(|code| code != 0)
            && err.text.to_lowercase().contains("read-only file system")
        {
            Some(escalation::EFFECTIVE_MODE)
        } else {
            None
        };
        let exit = if let Some(name) = &signal {
            Exit::Signal(name)
        } else {
            match exit.code {
                Some(code) => Exit::Code(code),
                None => Exit::Code(0),
            }
        };
        // Whether the call settled for the notice: a zero exit, or exit 1
        // from a search that found nothing. Any other exit carries no line.
        let noticed = matches!(exit, Exit::Code(0) | Exit::Code(1));
        // The exit code the repeat notice sees, taken before `exit` rides
        // into the render: `Exit::Code` only, as in [`Self::bash_foreground`].
        let repeat_code = match &exit {
            Exit::Code(code) => Some(*code),
            Exit::Signal(_) => None,
        };
        let mut text = render_bash(&BashResult {
            stdout: Stream {
                text: &out.text,
                truncated: out.truncated,
                spill_path: out_spill.as_deref(),
            },
            stderr: Stream {
                text: &err.text,
                truncated: err.truncated,
                spill_path: err_spill.as_deref(),
            },
            exit,
            timed_out_ms: None,
            stopped: None,
            denied_mode,
        });
        // The slow-search notice, on the same rule as
        // [`Self::bash_foreground`]: a job that failed for another reason
        // or was denied never carries it.
        if noticed
            && denied_mode.is_none()
            && let Some(line) = search_notice::slow_search_notice(&plan.command, took)
        {
            search_notice::append_notice(&mut text, &line);
        }
        // The repeat notice, on the same rule as [`Self::bash_foreground`]:
        // every settled result carries it, whatever the exit code.
        if let Some(key) = test_key(&plan.command) {
            if let Some(failed) = run_outcome(&text, repeat_code)
                && let Some(line) = self.repeat_runs.borrow_mut().note(&key, failed)
            {
                search_notice::append_notice(&mut text, &line);
            }
        }
        text
    }

    /// `grep`: one ripgrep content search, rendered like dsh's grep tool.
    fn grep(&self, arguments: &str) -> (String, bool) {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let pattern = match args.get("pattern") {
            None => return (missing_property("pattern"), true),
            Some(value) => match value.as_str() {
                Some(pattern) if !pattern.is_empty() => pattern,
                _ => {
                    return (
                        "Error: invalid arguments: pattern must be a non-empty string".to_string(),
                        true,
                    )
                }
            },
        };
        let path = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => Some(path),
                _ => {
                    return (
                        "Error: invalid arguments: path must be a non-empty string when given"
                            .to_string(),
                        true,
                    )
                }
            },
        };
        // The 2026-12-21 audit: a leading "~" means the home folder.
        let path = path.map(|path| self.expand_tilde(path));
        let include = match args.get("include") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                // An empty include is the same as none, as in dsh.
                Some("") => None,
                Some(include) => match validate_include(include) {
                    Ok(()) => Some(include),
                    Err(message) => {
                        return (format!("Error: invalid arguments: {message}"), true)
                    }
                },
                _ => {
                    return (
                        "Error: invalid arguments: include must be a string when given".to_string(),
                        true,
                    )
                }
            },
        };
        let mut argv = vec!["--json".to_string(), format!("--regexp={pattern}")];
        if let Some(include) = &include {
            argv.push(format!("--glob={include}"));
        }
        if let Some(path) = &path {
            argv.push("--".to_string());
            argv.push(path.to_string());
        }
        let run = match self.run_search("grep", &argv) {
            Ok(run) => run,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let mut matches = Vec::new();
        for line in run.stdout.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match parse_grep_match(line) {
                Ok(Some(found)) => matches.push(found),
                Ok(None) => {}
                Err(message) => return (message, true),
            }
        }
        let seen = matches.len();
        let partial = match classify_search("grep", &run, seen) {
            Ok(partial) => partial,
            Err(message) => return (format!("Error: {message}"), true),
        };
        // Keep the first matches, grouped by file in first-seen order; the
        // complete list backs the spill file when the result is capped.
        let mut sections: Vec<(String, Vec<String>)> = Vec::new();
        let mut all_sections: Vec<(String, Vec<String>)> = Vec::new();
        let mut kept = 0;
        for found in &matches {
            let relative = self.to_workdir_relative(&found.path);
            let text = format!("Line {}: {}", found.line_number, preview_line(&found.line));
            push_section_line(&mut all_sections, &relative, &text);
            if kept < GREP_MAX_MATCHES {
                push_section_line(&mut sections, &relative, &text);
                kept += 1;
            }
        }
        let truncated = seen > GREP_MAX_MATCHES;
        let mut result = if kept == 0 {
            "No matches found".to_string()
        } else {
            let header = if truncated {
                format!("Found {kept} of {seen} matches")
            } else if kept == 1 {
                "Found 1 match".to_string()
            } else {
                format!("Found {kept} matches")
            };
            let full = format!("{}\n\n{}", header, format_grep_sections(&sections));
            if truncated {
                // The spill artifact holds the COMPLETE result: preview each
                // line, but keep every match (no inline cap), as dsh's
                // over-cap post-execute spill does.
                let noun = if seen == 1 { "match" } else { "matches" };
                let complete = format!(
                    "Found {seen} {noun}\n\n{}",
                    format_grep_sections(&all_sections)
                );
                let recovery = match save_complete_grep_result(&complete) {
                    Some(path) => format!(
                        "Full grep result stored at: {}. {GREP_SPILL_RETRIEVAL_HINT}",
                        path.display()
                    ),
                    // A failed save keeps the current text: the model still
                    // sees the inline matches and the could-not-save note.
                    None => GREP_SPILL_FAILED.to_string(),
                };
                format!("{full}\n\n({recovery})")
            } else {
                full
            }
        };
        if let Some(incomplete) = partial {
            result = if incomplete.is_empty() {
                format!("{result}\n\n{PARTIAL_SEARCH_NOTE}")
            } else {
                format!("{result}\n\n{incomplete}\n\n{PARTIAL_SEARCH_NOTE}")
            };
        }
        (result, false)
    }

    /// `glob`: one ripgrep file listing, rendered like dsh's glob tool.
    fn glob(&self, arguments: &str) -> (String, bool) {
        let args = match parse_object(arguments) {
            Ok(args) => args,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let pattern = match args.get("pattern") {
            None => return (missing_property("pattern"), true),
            Some(value) => match value.as_str() {
                Some(pattern) if !pattern.trim().is_empty() => pattern,
                _ => {
                    return (
                        "Error: invalid arguments: pattern must be a non-empty string".to_string(),
                        true,
                    )
                }
            },
        };
        let path = match args.get("path") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => Some(path),
                _ => {
                    return (
                        "Error: invalid arguments: path must be a non-empty string when given"
                            .to_string(),
                        true,
                    )
                }
            },
        };
        // The 2026-12-21 audit: a leading "~" means the home folder.
        let path = path.map(|path| self.expand_tilde(path));
        let argv = build_glob_command(pattern, path.as_deref());
        let run = match self.run_search("glob", &argv) {
            Ok(run) => run,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let mut paths: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for line in run.stdout.lines() {
            if line.is_empty() {
                continue;
            }
            let relative = self.to_workdir_relative(line);
            if seen.contains(&relative) {
                continue;
            }
            seen.push(relative.clone());
            paths.push(relative);
        }
        let found = paths.len();
        let partial = match classify_search("glob", &run, found) {
            Ok(partial) => partial,
            Err(message) => return (format!("Error: {message}"), true),
        };
        let mut result = if paths.is_empty() {
            "No files found".to_string()
        } else if paths.len() <= GLOB_MAX_RESULTS {
            paths.join("\n")
        } else {
            format!(
                "{}\n\n(Showing {} of {} paths. The complete result could not be saved; narrow pattern or path to see more.)",
                paths[..GLOB_MAX_RESULTS].join("\n"),
                GLOB_MAX_RESULTS,
                paths.len()
            )
        };
        if let Some(incomplete) = partial {
            result = if incomplete.is_empty() {
                format!("{result}\n\n{PARTIAL_SEARCH_NOTE}")
            } else {
                format!("{result}\n\n{incomplete}\n\n{PARTIAL_SEARCH_NOTE}")
            };
        }
        (result, false)
    }

    /// `edit`: validate the arguments exactly as before, minus the
    /// `sandbox_permissions` rejection: the argument now rides
    /// [`escalation::resolve`] (piece 8 step 12).
    fn edit_validate(&self, args: &Value) -> Result<EditPlan, String> {
        let file_path = match args.get("file_path") {
            None => return Err(missing_property("file_path")),
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return Err(
                        "Error: invalid arguments: file_path must be a non-empty string"
                            .to_string(),
                    )
                }
            },
        };
        // The 2026-12-21 audit: a leading "~" means the home folder, and it
        // expands before the sandbox and approval rules see the path.
        let file_path = self.expand_tilde(file_path);
        let old_string = match args.get("old_string") {
            None => return Err(missing_property("old_string")),
            Some(value) => match value.as_str() {
                Some(text) if !text.is_empty() => text,
                _ => {
                    return Err(
                        "Error: invalid arguments: old_string must be a non-empty string"
                            .to_string(),
                    )
                }
            },
        };
        let new_string = match args.get("new_string") {
            None => return Err(missing_property("new_string")),
            Some(value) => match value.as_str() {
                Some(text) => text,
                _ => {
                    return Err(
                        "Error: invalid arguments: new_string must be a string".to_string()
                    )
                }
            },
        };
        if old_string == new_string {
            return Err(
                "Error: invalid arguments: old_string and new_string must differ".to_string()
            );
        }
        // The fold of applied edits (2026-12-26): a note a fold left is not
        // file content; when the old text has none of it, the new text may
        // not carry it back in.
        if new_string.contains(FOLD_NOTE_START) && !old_string.contains(FOLD_NOTE_START) {
            return Err(fold_note_guard_error());
        }
        let replace_all = match args.get("replace_all") {
            None | Some(Value::Null) => false,
            Some(value) => match value.as_bool() {
                Some(flag) => flag,
                None => {
                    return Err(
                        "Error: invalid arguments: replace_all must be a boolean".to_string()
                    )
                }
            },
        };
        let display = self.display_path(&file_path);
        let shown = display.to_string_lossy().into_owned();
        let real = match self.resolve_target(&display) {
            Ok(real) => real,
            Err(message) => return Err(format!("Error: {message}")),
        };
        Ok(EditPlan {
            shown,
            real,
            old_string: old_string.to_string(),
            new_string: new_string.to_string(),
            replace_all,
        })
    }

    /// `edit`: one literal replacement inside a file a `read` has seen.
    /// `escalated` is true only for a granted danger-full-access ask (piece
    /// 8 step 12): the working-directory containment check is lifted, the
    /// read-before-edit requirement stays.
    fn edit_apply(&mut self, plan: &EditPlan, escalated: bool) -> (String, bool) {
        let shown = &plan.shown;
        let real = &plan.real;
        if !escalated && !real.starts_with(&self.cwd_real) {
            return (
                format!("Error: cannot edit \"{shown}\": path is outside the working directory"),
                true,
            );
        }
        // The version check no longer refuses on its own (2026-12-23):
        // remember which case this is, and decide after counting
        // matches. An old_string that occurs exactly once in the
        // current file is proof enough, even when the file was not read
        // or changed since it was read.
        let read_case = match self.observed.get(real) {
            Some(expected) => {
                let metadata = match fs::metadata(real) {
                    Ok(metadata) => metadata,
                    Err(_) => {
                        return (
                            format!(
                            "Error: cannot edit \"{shown}\": file changed since it was read — re-read the file, then retry"
                            ),
                            true,
                        )
                    }
                };
                if !metadata.is_file() {
                    return (format!("Error: cannot edit \"{shown}\": not a regular file"), true);
                }
                if version_of(&metadata) != *expected {
                    ReadCase::Changed
                } else {
                    ReadCase::Fresh
                }
            }
            None => {
                // A file this session never read: the checks that
                // refused this state before the change keep their
                // refusal text, and an exact unique match goes through
                // below.
                match fs::metadata(real) {
                    Ok(metadata) if metadata.is_file() => ReadCase::NotRead,
                    _ => {
                        return (
                            format!(
                            "Error: cannot modify \"{shown}\": file has not been read — read the file, then retry"
                            ),
                            true,
                        )
                    }
                }
            }
        };
        // The refusal text today gives when the edit does not go
        // through on its own; `None` for a fresh file, whose refusals
        // are the content-level messages.
        let stale_refusal = match read_case {
            ReadCase::Fresh => None,
            ReadCase::NotRead => Some(format!(
                "Error: cannot modify \"{shown}\": file has not been read — read the file, then retry"
            )),
            ReadCase::Changed => Some(format!(
                "Error: cannot edit \"{shown}\": file changed since it was read — re-read the file, then retry"
            )),
        };
        let raw = match fs::read(real) {
            Ok(raw) => raw,
            Err(error) => {
                return (format!("Error: cannot edit \"{shown}\": {}", io_why(&error)), true)
            }
        };
        if raw.contains(&0) {
            return (format!("Error: cannot edit \"{shown}\": binary file"), true);
        }
        let text = match String::from_utf8(raw) {
            Ok(text) => text,
            Err(_) => {
                return (
                    format!("Error: cannot edit \"{shown}\": invalid UTF-8 text"),
                    true,
                )
            }
        };
        // dsh edits LF-normalized text and restores the file's own line
        // endings afterwards.
        let crlf = crlf_of(&text);
        let content = text.replace("\r\n", "\n");
        let old = plan.old_string.replace("\r\n", "\n");
        let new = plan.new_string.replace("\r\n", "\n");
        if old.is_empty() {
            if let Some(message) = &stale_refusal {
                return (message.clone(), true);
            }
            return ("Error: old_string must be a non-empty string".to_string(), true);
        }
        let mut count = 0;
        let mut rest = content.as_str();
        while let Some(position) = rest.find(&old) {
            count += 1;
            rest = &rest[position + old.len()..];
        }
        if count == 0 {
            if let Some(message) = &stale_refusal {
                return (message.clone(), true);
            }
            return (format!("Error: old_string was not found in \"{shown}\""), true);
        }
        if count > 1 && !plan.replace_all {
            if let Some(message) = &stale_refusal {
                return (message.clone(), true);
            }
            return (
                format!(
                "Error: old_string matched {count} times in \"{shown}\"; provide a more specific old_string or set replace_all to true"
                ),
                true,
            );
        }
        // replace_all only goes through on a file read in its current
        // version: for a stale file, an exact unique match is the only
        // edit that applies.
        if plan.replace_all && let Some(message) = &stale_refusal {
            return (message.clone(), true);
        }
        let updated = content.replace(&old, &new);
        let final_text = if crlf {
            updated.replace('\n', "\r\n")
        } else {
            updated
        };
        if let Err(error) = fs::write(real, final_text.as_bytes()) {
            return (format!("Error: cannot edit \"{shown}\": {}", io_why(&error)), true);
        }
        // An edit of a file that was not read in its current version
        // leaves no read record: `write` keeps refusing to replace a
        // file that was never read in full.
        if read_case == ReadCase::Fresh && let Ok(metadata) = fs::metadata(real) {
            self.observed.insert(real.clone(), version_of(&metadata));
        }
        if plan.replace_all {
            (
                format!(
                "The file {shown} has been updated. All occurrences were successfully replaced."
                ),
                false,
            )
        } else if read_case == ReadCase::Fresh {
            (format!("The file {shown} has been updated successfully."), false)
        } else {
            (
                format!(
                "The file {shown} has been updated successfully. It was not read in its current version: read it before you rely on the rest of it."
                ),
                false,
            )
        }
    }

    /// `write`: create or fully replace a text file, after a `read` (or an
    /// earlier `write` of this session) recorded its version.
    /// `write`: validate the arguments exactly as before, minus the
    /// `sandbox_permissions` rejection: the argument now rides
    /// [`escalation::resolve`] (piece 8 step 12).
    fn write_validate(&self, args: &Value) -> Result<WritePlan, String> {
        let file_path = match args.get("file_path") {
            None => return Err(missing_property("file_path")),
            Some(value) => match value.as_str() {
                Some(path) if !path.trim().is_empty() => path,
                _ => {
                    return Err(
                        "Error: invalid arguments: file_path must be a non-empty string"
                            .to_string(),
                    )
                }
            },
        };
        // The 2026-12-21 audit: a leading "~" means the home folder, and it
        // expands before the sandbox and approval rules see the path.
        let file_path = self.expand_tilde(file_path);
        let content = match args.get("content") {
            None => return Err(missing_property("content")),
            Some(value) => match value.as_str() {
                Some(content) => content,
                _ => {
                    return Err(
                        "Error: invalid arguments: content must be a string".to_string()
                    )
                }
            },
        };
        // The fold of applied edits (2026-12-26): a note a fold left is not
        // file content; a write may not carry it back in.
        if content.contains(FOLD_NOTE_START) {
            return Err(fold_note_guard_error());
        }
        let display = self.display_path(&file_path);
        let shown = display.to_string_lossy().into_owned();
        let real = match self.resolve_target(&display) {
            Ok(real) => real,
            Err(message) => return Err(format!("Error: {message}")),
        };
        Ok(WritePlan {
            shown,
            real,
            content: content.to_string(),
        })
    }

    /// `write`: create or fully replace a text file, after a `read` (or an
    /// earlier `write` of this session) recorded its version. `escalated`
    /// is true only for a granted danger-full-access ask (piece 8 step 12):
    /// the working-directory containment check is lifted, the read-before-
    /// write requirement stays.
    fn write_apply(&mut self, plan: &WritePlan, escalated: bool) -> (String, bool) {
        let shown = &plan.shown;
        let real = &plan.real;
        let content = &plan.content;
        if !escalated && !real.starts_with(&self.cwd_real) {
            return (
                format!(
                    "Error: cannot write \"{shown}\": path is outside the working directory"
                ),
                true,
            );
        }
        let expected = self.observed.get(real).cloned();
        let existing = fs::metadata(real).ok();
        if let Some(metadata) = &existing && !metadata.is_file() {
            return (format!("Error: cannot write \"{shown}\": not a regular file"), true);
        }
        match expected {
            Some(expected) => match &existing {
                None => {
                    return (
                        format!(
                            "Error: cannot write \"{shown}\": file no longer exists — re-read the file, then retry"
                        ),
                        true,
                    )
                }
                Some(metadata) if version_of(metadata) != expected => {
                    return (
                        format!(
                            "Error: cannot write \"{shown}\": file changed since it was read — re-read the file, then retry"
                        ),
                        true,
                    )
                }
                Some(_) => {}
            },
            None => {
                if existing.is_some() {
                    return (
                        format!(
                            "Error: cannot modify \"{shown}\": file has not been read — read the file, then retry"
                        ),
                        true,
                    );
                }
            }
        }
        // dsh's publish step creates the destination's parent directory
        // before staging the file (file-operations `mkdir recursive`); the
        // checks above — including the containment gate — ran first, so a
        // denied or unapproved outside path never reaches the mkdir.
        if let Some(parent) = real.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            return (format!("Error: cannot write \"{shown}\": {}", io_why(&error)), true);
        }
        if let Err(error) = fs::write(real, content.as_bytes()) {
            return (format!("Error: cannot write \"{shown}\": {}", io_why(&error)), true);
        }
        if let Ok(metadata) = fs::metadata(real) {
            self.observed.insert(real.clone(), version_of(&metadata));
        }
        let verb = if existing.is_some() {
            "Updated"
        } else {
            "Created"
        };
        (
            format!(
                "<path>{shown}</path>\n<type>file</type>\n<content>\n{verb} file\n</content>"
            ),
            false,
        )
    }

    /// The display path of one `file_path` argument, as dsh's
    /// `path.resolve` shows it: the working directory joined with the
    /// argument (an absolute argument replaces it), normalized lexically.
    fn display_path(&self, file_path: &str) -> PathBuf {
        let joined = if Path::new(file_path).is_absolute() {
            Path::new(file_path).to_path_buf()
        } else {
            self.cwd.join(file_path)
        };
        let mut result = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    result.pop();
                }
                other => result.push(other.as_os_str()),
            }
        }
        if result.as_os_str().is_empty() {
            result.push("/");
        }
        result
    }

    /// Resolve one display path to its real path, as dsh's `resolveTarget`
    /// does: canonicalize it; a dangling final symlink resolves through
    /// its target; an absent file resolves its nearest existing ancestor
    /// and joins the missing segments onto it. The failure is the exact
    /// text the model sees.
    fn resolve_target(&self, display: &Path) -> Result<PathBuf, String> {
        let shown = display.to_string_lossy().into_owned();
        match fs::canonicalize(display) {
            Ok(real) => return Ok(real),
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(resolve_why(&shown, &error));
            }
            Err(_) => {}
        }
        // A dangling final symlink resolves through its target, as
        // Node's realpath does.
        if let Ok(target) = fs::read_link(display) {
            let base = if target.is_absolute() {
                PathBuf::new()
            } else {
                display.parent().unwrap_or(Path::new(".")).to_path_buf()
            };
            return self.resolve_target(&base.join(target));
        }
        // Absent: walk to the nearest existing ancestor and join the
        // missing segments onto it.
        let mut segments: Vec<OsString> =
            vec![display.file_name().unwrap_or_default().to_os_string()];
        let mut ancestor = display.parent();
        while let Some(current) = ancestor {
            match fs::canonicalize(current) {
                Ok(real) => {
                    if segments.iter().any(|name| name == "..") {
                        return Err(format!(
                            "cannot resolve \"{shown}\": parent traversal crosses a missing directory"
                        ));
                    }
                    let mut real = real;
                    // The walk inserts each missing segment at index 0, so
                    // the vector already holds them shallow-to-deep: join
                    // it in order (a reversed join swapped multi-segment
                    // missing paths, e.g. a/b/c.txt into c.txt/b/a).
                    for name in segments.iter() {
                        real.push(name);
                    }
                    return Ok(real);
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    if current.parent() == Some(current) {
                        // Nothing exists above: the display path is its
                        // own real path, as in dsh.
                        return Ok(display.to_path_buf());
                    }
                    segments.insert(
                        0,
                        current.file_name().unwrap_or_default().to_os_string(),
                    );
                    ancestor = current.parent();
                }
                Err(error) => return Err(resolve_why(&shown, &error)),
            }
        }
        Ok(display.to_path_buf())
    }

    /// Run ripgrep in the working directory with a wall-clock budget, as
    /// dsh's search host does: `rg --no-config <argv>`, piped streams,
    /// killed on timeout. A launch or timeout failure is the error text.
    fn run_search(&self, tool: &str, argv: &[String]) -> Result<SearchRun, String> {
        let mut command = std::process::Command::new(ripgrep_path());
        command
            .arg("--no-config")
            .args(argv)
            .current_dir(&self.cwd)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            format!(
                "{tool} could not start its search command (ripgrep launch failed): {error}. Install ripgrep (rg) or set DSH_RS_RG."
            )
        })?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let out_task = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stdout.read_to_end(&mut buffer);
            buffer
        });
        let err_task = std::thread::spawn(move || {
            let mut buffer = Vec::new();
            let _ = stderr.read_to_end(&mut buffer);
            buffer
        });
        let deadline = Instant::now() + Duration::from_millis(SEARCH_TIMEOUT_MS);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => return Err(format!("{tool} search failed: {error}")),
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{tool} was aborted before completion (tool timeout or caller cancellation)"
                ));
            }
            std::thread::sleep(SEARCH_POLL);
        };
        let stdout = out_task.join().unwrap_or_default();
        let stderr = err_task.join().unwrap_or_default();
        Ok(SearchRun {
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            code: status.code(),
            signal: status.signal(),
        })
    }

    /// A path as the model asked for it: inside the working directory it
    /// is relative to it, as in dsh's search results.
    fn to_workdir_relative(&self, path: &str) -> String {
        if let Ok(rest) = Path::new(path).strip_prefix(&self.cwd) {
            let relative = rest.to_string_lossy();
            return if relative.is_empty() {
                ".".to_string()
            } else {
                relative.into_owned()
            };
        }
        path.to_string()
    }
}

/// Whether a settled run of a test command failed, passed, or does not
/// count: `Some(true)` when the text holds a failure marker
/// ("test result: FAILED", "panicked at", "error: could not compile" or
/// "error[E") or the exit code is `Some` and not zero (a pipe often hides
/// the exit code); `Some(false)` when the text holds "test result: ok" and
/// none of those markers; `None` with neither — a run that counted neither,
/// never counted.
pub fn run_outcome(text: &str, exit_code: Option<i32>) -> Option<bool> {
    let failed = text.contains("test result: FAILED")
        || text.contains("panicked at")
        || text.contains("error: could not compile")
        || text.contains("error[E");
    if failed {
        return Some(true);
    }
    if exit_code.is_some_and(|code| code != 0) {
        return Some(true);
    }
    if text.contains("test result: ok") {
        return Some(false);
    }
    None
}

impl Tools for LocalTools {
    fn call(&mut self, call: &ToolCall) -> ToolOutcome {
        let (content, is_error, approvals) = self.dispatch(call, None);
        ToolOutcome {
            content,
            is_error,
            approvals,
        }
    }

    /// This task: the same call with the approval moments reported as they
    /// happen — [`ApprovalMoment::Asked`] when the question is shown to the
    /// user, [`ApprovalMoment::Decided`] when the answer arrives — so the
    /// loop logs `approval/asked` and `approval/decided` at those two
    /// moments and the wait for the answer is measurable in the log.
    fn call_with_approval_moments(
        &mut self,
        call: &ToolCall,
        on_moment: &mut dyn FnMut(ApprovalMoment<'_>),
    ) -> ToolOutcome {
        let (content, is_error, approvals) = self.dispatch(call, Some(on_moment));
        ToolOutcome {
            content,
            is_error,
            approvals,
        }
    }

    fn drain_job_events(&mut self) -> Vec<(String, Value)> {
        match &self.jobs {
            Some(jobs) => jobs
                .borrow_mut()
                .take_events()
                .into_iter()
                .map(|event| (event.ty, event.data))
                .collect(),
            None => Vec::new(),
        }
    }
}

/// A validated bash/edit/write call, ready to run confined or escalated.
enum ValidatedCall {
    Bash(BashPlan),
    Edit(EditPlan),
    Write(WritePlan),
}

impl LocalTools {
    /// One call, dispatched (piece 8 step 12): read/grep/glob run and
    /// report; bash/edit/write validate, pass the escalation gate, and run.
    /// Every failure is text for the model with `is_error` true; a ran call
    /// is never an error. `on_moment` (this task) reports the approval
    /// moments as they happen; the non-escalating arms never ask, so they
    /// ignore it.
    fn dispatch(
        &mut self,
        call: &ToolCall,
        on_moment: Option<&mut dyn FnMut(ApprovalMoment<'_>)>,
    ) -> (String, bool, Vec<ApprovalRecord>) {
        match call.name.as_str() {
            "read" => {
                let (content, is_error) = self.read(&call.arguments);
                (content, is_error, Vec::new())
            }
            "read_image" => {
                let (content, is_error) = self.read_image(&call.arguments);
                (content, is_error, Vec::new())
            }
            "grep" => {
                let (content, is_error) = self.grep(&call.arguments);
                (content, is_error, Vec::new())
            }
            "glob" => {
                let (content, is_error) = self.glob(&call.arguments);
                (content, is_error, Vec::new())
            }
            "bash" | "edit" | "write" => match parse_object(&call.arguments) {
                Ok(args) => self.escalated_tool(call, &args, on_moment),
                Err(message) => (format!("Error: {message}"), true, Vec::new()),
            },
            // The job tools (piece: background commands): they read the
            // session's registry; without one the model is not offered them
            // and a stray call answers like every unknown tool.
            "job_output" | "job_list" | "job_kill" => match &self.jobs {
                Some(jobs) => {
                    let (content, is_error) = crate::jobs::job_tool(
                        &call.name,
                        &call.arguments,
                        &mut jobs.borrow_mut(),
                        self.interrupted.as_deref(),
                    );
                    (content, is_error, Vec::new())
                }
                None => (
                    format!("Error: tool \"{}\" is not available in dsh-rs yet", call.name),
                    true,
                    Vec::new(),
                ),
            },
            other => (
                format!("Error: tool \"{other}\" is not available in dsh-rs yet"),
                true,
                Vec::new(),
            ),
        }
    }

    /// bash/edit/write: validate the tool's own arguments first — dsh
    /// validates the call against the tool schema before the approval gate,
    /// so a malformed call never reaches the judge or the user — then the
    /// escalation gate, then the run (piece 8 step 12).
    fn escalated_tool(
        &mut self,
        call: &ToolCall,
        args: &Value,
        mut on_moment: Option<&mut dyn FnMut(ApprovalMoment<'_>)>,
    ) -> (String, bool, Vec<ApprovalRecord>) {
        let plan = match call.name.as_str() {
            "bash" => self.bash_validate(args).map(ValidatedCall::Bash),
            "edit" => self.edit_validate(args).map(ValidatedCall::Edit),
            "write" => self.write_validate(args).map(ValidatedCall::Write),
            _ => unreachable!("dispatch routes only bash, edit and write here"),
        };
        let plan = match plan {
            Ok(plan) => plan,
            Err(text) => return (text, true, Vec::new()),
        };
        // The escalation request: pairing validation, the closed target
        // vocabulary, the no-op rule. An invalid request is an error with no
        // events: nothing was asked, nothing ran.
        let widened = match escalation::resolve(args) {
            Ok(Some(escalation::EscalationPlan::Widen { mode, justification })) => {
                Some((mode, justification))
            }
            // No request, or a target that is the effective mode: the call
            // runs normally, with no judge ask and no approval events.
            Ok(_) => None,
            Err(text) => return (format!("Error: {text}"), true, Vec::new()),
        };
        let Some((mode, justification)) = widened else {
            let (content, is_error) = self.run_validated(&plan, false, &call.id);
            return (content, is_error, Vec::new());
        };
        // The protected folder (the two-agent run's `--protect DIR`): an
        // escalated call that points into it is refused here, before the
        // judge — not judged, not sent to the user, not run — and the
        // record says the rule, as the other refusals do.
        if let Some(dir) = &self.protect_dir
            && self.points_into_protected(dir, &plan, args)
        {
            let reason = escalation::escalation_reason(&mode, &justification);
            let id = approval_id();
            let text = format!(
                "{} is the original repo and is protected. Work in your folder: {}.",
                dir.display(),
                self.cwd.display()
            );
            let record = approval_record(
                &id,
                call,
                &reason,
                ApprovalOutcome::Rejected,
                DecidedBy::Judge("deny.protected-folder".to_string()),
            );
            // No question reaches the user: both moments fire here, in
            // order — the pair the loop wrote at the call's end before this
            // task.
            if let Some(report) = on_moment.as_mut() {
                report(ApprovalMoment::Asked(&ApprovalAskInfo::from_record(&record)));
                report(ApprovalMoment::Decided(&record));
            }
            return (text, true, vec![record]);
        }
        // The first try (piece: stop the first try): a widened bash call
        // that changes the NVIDIA driver or the kernel is not run, not
        // judged and not sent to the user the first time its kind appears
        // in the session: the warning rides back as an error and the agent
        // must search and explain before asking again. A later call of the
        // same kind goes on as today.
        if call.name == "bash"
            && let ValidatedCall::Bash(plan) = &plan
            && let Some(change) = dsh_guard::driver::system_change(&plan.command)
            && !self.system_changes_seen.contains(&change)
        {
            self.system_changes_seen.push(change);
            let reason = escalation::escalation_reason(&mode, &justification);
            let id = approval_id();
            let text = format!(
                "{} Not run. Before you ask again: check what is installed now, search the exact versions in English and in Chinese with --zh, and tell the user in your reply why this is needed and how to undo it. If the user already asked for exactly this, send the same command again.",
                change.warning()
            );
            let record = approval_record(
                &id,
                call,
                &reason,
                ApprovalOutcome::Rejected,
                DecidedBy::Judge("deny.system-change-first-try".to_string()),
            );
            // No question reaches the user: both moments fire here, in
            // order — the pair the loop wrote at the call's end before this
            // task.
            if let Some(report) = on_moment.as_mut() {
                report(ApprovalMoment::Asked(&ApprovalAskInfo::from_record(&record)));
                report(ApprovalMoment::Decided(&record));
            }
            return (text, true, vec![record]);
        }
        // A widened request: the guard judge decides first. The reason is
        // dsh's audit format; the judge parses the mode back out of it.
        let reason = escalation::escalation_reason(&mode, &justification);
        let request = dsh_guard::Request {
            tool_name: call.name.clone(),
            arguments: args.clone(),
            escalation: dsh_guard::escalation_mode(Some(reason.as_str())),
            session_cwd: Some(self.cwd.to_string_lossy().into_owned()),
            home_dir: self.home_dir.clone(),
        };
        let id = approval_id();
        match dsh_guard::judge(&request) {
            // The judge claims the ask: the call runs at the requested mode
            // without a user ask (dsh's allow rules, e.g. a write inside
            // $HOME), and the record says the judge decided.
            dsh_guard::Verdict::Allow { rule } => {
                let record = approval_record(
                    &id, call, &reason, ApprovalOutcome::AllowedOnce, DecidedBy::Judge(rule),
                );
                // No question reaches the user: both moments fire here, in
                // order — the pair the loop wrote at the call's end before
                // this task.
                if let Some(report) = on_moment.as_mut() {
                    report(ApprovalMoment::Asked(&ApprovalAskInfo::from_record(&record)));
                    report(ApprovalMoment::Decided(&record));
                }
                let (content, is_error) = self.run_validated(&plan, true, &call.id);
                (content, is_error, vec![record])
            }
            // The judge defers: the approver answers.
            dsh_guard::Verdict::Defer { rule } => {
                let target = self.escalation_target(&call.name, args);
                let ask = crate::approval::EscalationAsk {
                    tool_name: &call.name,
                    target: &target,
                    mode: &mode,
                    justification: &justification,
                    rule: &rule,
                    call_id: &call.id,
                    arguments: args,
                };
                // This task: the question is about to reach the user —
                // `approval/asked` rides this moment and the wait for the
                // answer starts here; `approval/decided` rides the moment
                // the answer arrives, in every branch below.
                if let Some(report) = on_moment.as_mut() {
                    report(ApprovalMoment::Asked(&ApprovalAskInfo {
                        id: id.clone(),
                        tool_name: call.name.clone(),
                        call_id: call.id.clone(),
                        reason: reason.clone(),
                    }));
                }
                match self.approver.ask(&ask) {
                    // The answerer allowed this call: `allowed-once` over the
                    // wire, `y` at a terminal. An `allowed-turn` answer also
                    // lands here — the wire approver created the session's
                    // turn grant inside `ask` — and the record of the
                    // creating answer is the user's decision, as dsh's is.
                    AskOutcome::Allowed | AskOutcome::AllowedTurn => {
                        let record = approval_record(
                            &id,
                            call,
                            &reason,
                            ApprovalOutcome::AllowedOnce,
                            DecidedBy::User,
                        );
                        // The answer arrived: `approval/decided` rides it.
                        if let Some(report) = on_moment.as_mut() {
                            report(ApprovalMoment::Decided(&record));
                        }
                        let (content, is_error) = self.run_validated(&plan, true, &call.id);
                        (content, is_error, vec![record])
                    }
                    // An active turn grant covered this ask: no wire request
                    // went out, the call runs, and the pair is still logged —
                    // decided by the grant, not by a new answer.
                    AskOutcome::Covered => {
                        let record = approval_record(
                            &id,
                            call,
                            &reason,
                            ApprovalOutcome::AllowedOnce,
                            DecidedBy::TurnGrant,
                        );
                        if let Some(report) = on_moment.as_mut() {
                            report(ApprovalMoment::Decided(&record));
                        }
                        let (content, is_error) = self.run_validated(&plan, true, &call.id);
                        (content, is_error, vec![record])
                    }
                    AskOutcome::Rejected if self.approver_reaches_user => {
                        // dsh's rejection text (escalation.ts): the call stays
                        // denied; the model must stop and explain, not work
                        // around it.
                        let subject = if call.name == "bash" {
                            "command"
                        } else {
                            "operation"
                        };
                        let text = format!(
                            "Error: the user rejected escalating this {subject} to \"{mode}\"; it stays denied, so stop and explain instead of working around it"
                        );
                        let record = approval_record(
                            &id,
                            call,
                            &reason,
                            ApprovalOutcome::Rejected,
                            DecidedBy::User,
                        );
                        if let Some(report) = on_moment.as_mut() {
                            report(ApprovalMoment::Decided(&record));
                        }
                        (text, true, vec![record])
                    }
                    AskOutcome::Rejected => {
                        // dsh's unavailable text (escalation.ts): without an
                        // answerer the ask fails closed.
                        let text = format!(
                            "Error: sandbox escalation to \"{mode}\" requires approval, but no approval channel is available"
                        );
                        let record = approval_record(
                            &id,
                            call,
                            &reason,
                            ApprovalOutcome::Unavailable,
                            DecidedBy::NoTerminal,
                        );
                        if let Some(report) = on_moment.as_mut() {
                            report(ApprovalMoment::Decided(&record));
                        }
                        (text, true, vec![record])
                    }
                }
            }
        }
    }

    /// Run a validated call: `escalated` is true only for a granted
    /// danger-full-access ask. Bash drops the bwrap profile; edit/write
    /// lift the working-directory containment check. Read-before-edit stays.
    /// `call_id` rides the job events of a `bash` call (piece: background
    /// commands).
    fn run_validated(
        &mut self,
        plan: &ValidatedCall,
        escalated: bool,
        call_id: &str,
    ) -> (String, bool) {
        match plan {
            ValidatedCall::Bash(plan) => {
                let (content, is_error) = self.bash_apply(plan, !escalated, call_id);
                // A sudo that failed inside the sandbox: point at the root
                // terminal tool when it is installed.
                let run_as_root =
                    format!("{}/.local/bin/run_as_root", self.home_dir.trim_end_matches('/'));
                match root_terminal_hint(&plan.command, &content, &run_as_root) {
                    Some(hint) => (format!("{content}\n\n{hint}"), is_error),
                    None => (content, is_error),
                }
            }
            ValidatedCall::Edit(plan) => self.edit_apply(plan, escalated),
            ValidatedCall::Write(plan) => self.write_apply(plan, escalated),
        }
    }

    /// The exact command (bash) or resolved display path (edit/write) an
    /// approval prompt shows.
    fn escalation_target(&self, tool_name: &str, args: &Value) -> String {
        if tool_name == "bash" {
            return args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
        }
        let file_path = args
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // The 2026-12-21 audit: the prompt shows the expanded path, as the
        // sandbox and approval rules see it.
        self.display_path(&self.expand_tilde(file_path))
            .to_string_lossy()
            .into_owned()
    }

    /// True when an escalated call points into the protected folder: its
    /// file path or workdir sits in `dir` after ~, $HOME and ".." are
    /// resolved, or its bash command names `dir` in any of the three forms.
    fn points_into_protected(&self, dir: &Path, plan: &ValidatedCall, args: &Value) -> bool {
        let dir = self.resolve_for_protection(&dir.to_string_lossy());
        let file_path = args
            .get("file_path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match plan {
            ValidatedCall::Bash(plan) => {
                if let Some(workdir) = args.get("workdir").and_then(Value::as_str)
                    && !workdir.trim().is_empty()
                    && points_inside(&self.resolve_for_protection(workdir), &dir)
                {
                    return true;
                }
                self.names_protected(&plan.command, &dir)
            }
            ValidatedCall::Edit(plan) => file_points_inside(self, file_path, &plan.real, &plan.shown, &dir),
            ValidatedCall::Write(plan) => {
                file_points_inside(self, file_path, &plan.real, &plan.shown, &dir)
            }
        }
    }

    /// One path as the protection check sees it: `~` and `$HOME` expand to
    /// the home folder, a relative path joins the working directory, and
    /// `..` and `.` resolve.
    fn resolve_for_protection(&self, path: &str) -> PathBuf {
        let expanded = self.expand_home(path);
        let joined = if Path::new(&expanded).is_absolute() {
            PathBuf::from(&expanded)
        } else {
            self.cwd.join(&expanded)
        };
        let mut result = PathBuf::new();
        for component in joined.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    result.pop();
                }
                other => result.push(other.as_os_str()),
            }
        }
        result
    }

    /// `path` with `~` and a leading `$HOME` expanded to the home folder,
    /// on top of [`Self::expand_tilde`].
    fn expand_home(&self, path: &str) -> String {
        let path = self.expand_tilde(path);
        if path == "$HOME" {
            return self.home_dir.clone();
        }
        if let Some(rest) = path.strip_prefix("$HOME/") {
            return format!("{}/{}", self.home_dir.trim_end_matches('/'), rest);
        }
        path
    }

    /// True when the bash command names the protected folder in any of the
    /// three forms — the absolute path, `~/...` and `$HOME/...` — each as a
    /// whole path part.
    fn names_protected(&self, command: &str, dir: &Path) -> bool {
        let abs = dir.to_string_lossy().into_owned();
        let mut forms = Vec::with_capacity(3);
        forms.push(abs.clone());
        let home = self.home_dir.trim_end_matches('/');
        if !home.is_empty()
            && let Some(rest) = abs.strip_prefix(home)
            && rest.starts_with('/')
        {
            forms.push(format!("~{rest}"));
            forms.push(format!("$HOME{rest}"));
        }
        forms.iter().any(|form| names_form(command, form))
    }
}

/// True when a file tool's call points into `dir`: its file path resolves
/// into it, or the paths the tool resolved are in it.
fn file_points_inside(
    tools: &LocalTools,
    file_path: &str,
    real: &Path,
    shown: &str,
    dir: &Path,
) -> bool {
    if !file_path.trim().is_empty()
        && points_inside(&tools.resolve_for_protection(file_path), dir)
    {
        return true;
    }
    points_inside(real, dir) || points_inside(Path::new(shown), dir)
}

/// True when `path` sits in `dir`: the folder itself or inside it.
fn points_inside(path: &Path, dir: &Path) -> bool {
    path == dir || path.starts_with(dir)
}

/// True when `form` occurs in `text` as a whole path part: the characters
/// around the occurrence are not part of a name.
fn names_form(text: &str, form: &str) -> bool {
    text.match_indices(form).any(|(start, found)| {
        let before = start == 0 || !text[..start].chars().next_back().is_some_and(is_name_char);
        let end = start + found.len();
        let after = end >= text.len() || !text[end..].chars().next().is_some_and(is_name_char);
        before && after
    })
}

/// The characters that make up a path name; a `/` continues the path and
/// never blocks a match.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '.' || c == '-'
}

/// One approval record, as the loop logs it.
fn approval_record(
    id: &str,
    call: &ToolCall,
    reason: &str,
    outcome: ApprovalOutcome,
    decided_by: DecidedBy,
) -> ApprovalRecord {
    ApprovalRecord {
        id: id.to_string(),
        tool_name: call.name.clone(),
        call_id: call.id.clone(),
        reason: reason.to_string(),
        outcome,
        decided_by,
    }
}

/// The approval id (piece 8 step 12): a v4 uuid, as dsh generates one per
/// ask. The fallback only fires when /dev/urandom cannot be read — the
/// session log would have failed to open already — and a process-local
/// counter keeps the pair unique.
fn approval_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    crate::session_log::uuid_v4().unwrap_or_else(|| {
        format!("dsh-rs-escalation-{}", SEQ.fetch_add(1, Ordering::Relaxed))
    })
}

/// dsh's denial detection (piece 8 step 12): a confined run that exited
/// non-zero with the kernel's read-only refusal on stderr.
fn denial_detected(result: &dsh_exec::ExecResult) -> bool {
    result.exit_code.is_some_and(|code| code != 0)
        && result.stderr.text.to_lowercase().contains("read-only file system")
}

/// Parse the call's arguments as one JSON object; a failure is invalid
/// arguments for the model.
fn parse_object(arguments: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(arguments)
        .map_err(|error| format!("invalid arguments: {error}"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("invalid arguments: arguments must be a JSON object".to_string())
    }
}

/// Read one regular file. The failure is the exact text the model sees.
fn read_body(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => return Err(io_why(&error)),
    };
    if !metadata.is_file() {
        return Err("not a regular file".to_string());
    }
    match fs::read(path) {
        Ok(data) => Ok(data),
        Err(error) => Err(io_why(&error)),
    }
}

fn io_why(error: &std::io::Error) -> String {
    match error.kind() {
        // A parent that is a file (ENOTDIR) reads as "not found", as in dsh.
        ErrorKind::NotFound | ErrorKind::NotADirectory => "not found".to_string(),
        ErrorKind::PermissionDenied => "permission denied".to_string(),
        _ => error.to_string(),
    }
}

/// The format of `data` from its first bytes — never from its name — with
/// the marker extension it stores under: PNG, JPEG, WebP or GIF, and
/// `None` for anything else.
fn image_format(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        Some("png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("webp")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("gif")
    } else {
        None
    }
}

/// The name of a terminating signal for the "[killed by signal: ...]"
/// marker; unknown numbers fall back to "signal {n}". The job registry
/// renders killed jobs with it too (dsh's `processOutcome`).
pub(crate) fn signal_name(signal: i32) -> String {
    let name = match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        4 => "SIGILL",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        _ => return format!("signal {signal}"),
    };
    name.to_string()
}

/// The missing-required-property error of one argument.
fn missing_property(name: &str) -> String {
    format!("Error: invalid arguments: missing required property \"{name}\"")
}

/// The error of the fold-note guard (2026-12-26): a note a fold left is not
/// file content, so the edit and write tools refuse it back.
fn fold_note_guard_error() -> String {
    "Error: this text is a note from the harness, not file content. Read the file and send the real text."
        .to_string()
}

/// One finished ripgrep run: the captured streams and how it ended.
struct SearchRun {
    stdout: String,
    stderr: String,
    /// The exit code, or `None` when a signal ended the process.
    code: Option<i32>,
    /// The terminating signal number, when there was one.
    signal: Option<i32>,
}

/// The end state of a finished ripgrep run, as dsh's `classifySearchRun`:
/// `Ok(None)` is a complete result, `Ok(Some(stderr))` a partial one (the
/// search found matches but ripgrep reported an error for part of it), and
/// `Err` the exact failure text the model sees.
fn classify_search(tool: &str, run: &SearchRun, found: usize) -> Result<Option<String>, String> {
    if let Some(signal) = run.signal {
        return Err(format!(
            "{tool} search command was killed by signal {}",
            signal_name(signal)
        ));
    }
    let Some(code) = run.code else {
        return Err(format!("{tool} search command did not report an exit code"));
    };
    let stderr = run.stderr.trim();
    if code == 0 || code == 1 {
        return Ok(None);
    }
    let lower = stderr.to_lowercase();
    if lower.contains("regex parse error") || lower.contains("error parsing glob") {
        return Err(format!("{tool} pattern rejected by ripgrep: {stderr}"));
    }
    if code == 2 && found > 0 {
        return Ok(Some(stderr.to_string()));
    }
    let detail = if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    };
    Err(format!("{tool} search failed (exit {code}){detail}"))
}

/// One ripgrep `--json` record that is a match; other records are skipped.
struct GrepMatch {
    path: String,
    line_number: usize,
    line: String,
}

fn parse_grep_match(line: &str) -> Result<Option<GrepMatch>, String> {
    let malformed = |detail: &str| {
        format!("Error: grep received malformed ripgrep --json output ({detail})")
    };
    let value: Value =
        serde_json::from_str(line).map_err(|_| malformed("a line is not JSON"))?;
    if value.get("type").and_then(Value::as_str) != Some("match") {
        return Ok(None);
    }
    let data = value
        .get("data")
        .ok_or_else(|| malformed("a match record has no data"))?;
    let path = data
        .get("path")
        .and_then(|path| path.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("a match record has no path text"))?;
    let line_number = data
        .get("line_number")
        .and_then(Value::as_u64)
        .ok_or_else(|| malformed("a match record has no line number"))?;
    let lines = data.get("lines");
    let text = match lines
        .and_then(|lines| lines.get("text"))
        .and_then(Value::as_str)
    {
        Some(text) => strip_trailing_newline(text),
        None
            if lines
                .and_then(|lines| lines.get("bytes"))
                .and_then(Value::as_str)
                .is_some() =>
        {
            "(line is not valid UTF-8)".to_string()
        }
        _ => return Err(malformed("a match record has no line text or bytes")),
    };
    Ok(Some(GrepMatch {
        path: path.to_string(),
        line_number: line_number as usize,
        line: text,
    }))
}

/// Drop one trailing `\n` or `\r\n`, as dsh does on each matched line.
fn strip_trailing_newline(text: &str) -> String {
    if let Some(stripped) = text.strip_suffix("\r\n") {
        stripped.to_string()
    } else if let Some(stripped) = text.strip_suffix('\n') {
        stripped.to_string()
    } else {
        text.to_string()
    }
}

/// The preview of one matched line: at most 2000 bytes, cut on a UTF-8
/// boundary and marked when cut, as in dsh.
fn preview_line(line: &str) -> String {
    if line.len() <= GREP_MAX_LINE_BYTES {
        return line.to_string();
    }
    let mut end = GREP_MAX_LINE_BYTES;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} (line truncated)", &line[..end])
}

/// Render grouped match sections as dsh's `formatGrepMatches`: one section
/// per file, `Line {n}: {text}` entries joined by newlines, sections joined
/// by a blank line.
fn format_grep_sections(sections: &[(String, Vec<String>)]) -> String {
    sections
        .iter()
        .map(|(path, lines)| format!("{path}\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Append one rendered line to its file's section, creating the section on
/// first sight, so files keep their first-seen order as dsh does.
fn push_section_line(sections: &mut Vec<(String, Vec<String>)>, path: &str, text: &str) {
    // Matches arrive grouped by path, so the last section is the one that
    // grows in the common case: check it first and scan the whole vec only
    // when it is a different path. Same output as a full scan either way.
    match sections.last_mut() {
        Some((existing, lines)) if existing == path => {
            lines.push(text.to_string());
            return;
        }
        _ => {}
    }
    match sections
        .iter_mut()
        .find(|(existing, _)| existing == path)
    {
        Some((_, lines)) => lines.push(text.to_string()),
        None => sections.push((path.to_string(), vec![text.to_string()])),
    }
}

/// Save one complete formatted grep result to a private file under the
/// system temp directory, as dsh's spill store does: a private (0700)
/// directory with an unpredictable name, then one exclusive owner-only
/// (0600) file inside it. `None` on any failure — the caller keeps the
/// inline result and reports that the complete result could not be saved;
/// a spill failure never turns a successful search into an error.
fn save_complete_grep_result(content: &str) -> Option<PathBuf> {
    let base = std::env::temp_dir();
    let dir = loop {
        let dir = base.join(format!("{SPILL_DIR_PREFIX}{:016x}", spill_nonce()));
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&dir) {
            Ok(()) => break dir,
            // A name collision retries with a fresh nonce, as mkdtemp does.
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    };
    let path = dir.join(format!("{:012x}-{GREP_SPILL_NAME}", spill_nonce()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(_) => return None,
    };
    if file.write_all(content.as_bytes()).is_err() {
        return None;
    }
    // The create mode is masked by umask; pin 0600 so the saved result
    // stays owner-only whatever the umask is.
    if fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).is_err() {
        return None;
    }
    Some(path)
}

/// A fresh nonce for one spill name: the nanosecond clock, the process id,
/// and a per-process counter mixed together, so names are unpredictable and
/// never collide within one process.
fn spill_nonce() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos() as u64)
        .unwrap_or(0);
    let counter = NEXT.fetch_add(1, Ordering::Relaxed);
    nanos ^ ((std::process::id() as u64) << 24) ^ counter.rotate_left(40)
}

/// The `include` filter must be one positive glob, as in dsh.
fn validate_include(include: &str) -> Result<(), String> {
    if include.trim().is_empty() {
        return Err("include must be a non-empty glob when given".to_string());
    }
    if include.starts_with('!') {
        return Err(
            "include must be a positive glob filter; negated patterns (\"!…\") are not supported"
                .to_string(),
        );
    }
    let mut depth = 0usize;
    for character in include.chars() {
        match character {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                return Err(
                    "include must be one glob, not a comma-separated list (use {a,b} alternation instead)"
                        .to_string(),
                )
            }
            _ => {}
        }
    }
    Ok(())
}

/// The ripgrep arguments for one glob search, exactly as dsh's
/// `buildGlobCommand`: the file list, an optional directory prune, the
/// pattern, sort and hidden settings, and the version-control exclusions.
fn build_glob_command(pattern: &str, path: Option<&str>) -> Vec<String> {
    let mut argv = vec!["--files".to_string()];
    if path.is_none() {
        let segments: Vec<&str> = pattern.split('/').collect();
        let directories = &segments[..segments.len().saturating_sub(1)];
        if !directories.is_empty()
            && directories
                .iter()
                .copied()
                .all(|part| {
                    !part.is_empty()
                        && part.chars().all(|c| {
                            c.is_ascii_alphanumeric()
                                || c == '_'
                                || c == ' '
                                || c == '.'
                                || c == '-'
                        })
                        && part != "."
                        && part != ".."
                        && !GLOB_VCS_EXCLUDES.contains(&part)
                })
        {
            let mut unique: Vec<&str> = Vec::new();
            for part in directories {
                if !unique.contains(part) {
                    unique.push(part);
                }
            }
            let directory_glob = format!("--glob={{{}}}/", unique.join(","));
            if directory_glob.len() + "--glob=!**".len() + 2 <= 8 * 1024 {
                argv.push("--glob=!**".to_string());
                argv.push(directory_glob);
            }
        }
    }
    argv.push(format!("--glob={pattern}"));
    argv.extend([
        "--sort=modified".to_string(),
        "--no-ignore".to_string(),
        "--hidden".to_string(),
    ]);
    for name in GLOB_VCS_EXCLUDES {
        argv.push(format!("--glob=!**/{name}"));
        argv.push(format!("--glob=!**/{name}/**"));
    }
    if let Some(path) = path {
        argv.push("--".to_string());
        argv.push(path.to_string());
    }
    argv
}

/// The ripgrep binary: `DSH_RS_RG` first, when that names one; else the
/// packaged one from the dsh desktop app, when that file exists; else
/// `rg`, found through PATH.
fn ripgrep_path() -> PathBuf {
    if let Ok(path) = std::env::var("DSH_RS_RG") && !path.trim().is_empty() {
        return PathBuf::from(path);
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let packaged = PathBuf::from(home).join(
        "Applications/DeepSeek-Harness/resources/app.asar.unpacked/dsh/node_modules/@vscode/ripgrep-linux-x64/bin/rg",
    );
    packaged_or_rg(&packaged)
}

/// The choice after `DSH_RS_RG`: the packaged ripgrep binary at
/// `packaged` when that file exists, else `rg` from PATH.
fn packaged_or_rg(packaged: &Path) -> PathBuf {
    if packaged.exists() {
        packaged.to_path_buf()
    } else {
        PathBuf::from("rg")
    }
}

/// The version of a file as dsh records it: device, inode, size and the
/// mtime/ctime, so any change makes the version differ.
fn version_of(metadata: &fs::Metadata) -> String {
    let nanos = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    };
    format!(
        "{}:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        nanos(metadata.modified()),
        metadata.ctime()
    )
}

/// Whether a text is predominantly CRLF, as dsh's `crlfOf`: more `\r\n`
/// than lone `\n` in the first 4096 bytes.
fn crlf_of(text: &str) -> bool {
    let sample = &text.as_bytes()[..text.len().min(4096)];
    let crlf = sample.windows(2).filter(|pair| *pair == b"\r\n").count();
    let lf = sample.iter().filter(|byte| **byte == b'\n').count();
    crlf > lf - crlf
}

/// The "cannot resolve" reason of one failed canonicalization.
fn resolve_why(shown: &str, error: &std::io::Error) -> String {
    match error.kind() {
        ErrorKind::NotADirectory => {
            format!("cannot resolve \"{shown}\": a parent path segment is not a directory")
        }
        _ => format!("cannot resolve \"{shown}\": {}", io_why(error)),
    }
}

/// Whether `command` holds `word` as a whole word: no letter, digit or
/// underscore on either side, so `sudo_log.txt` is not a `sudo` command.
fn has_whole_word(command: &str, word: &str) -> bool {
    let free = |c: Option<char>| !matches!(c, Some(c) if c.is_alphanumeric() || c == '_');
    command.match_indices(word).any(|(start, _)| {
        let before = command[..start].chars().next_back();
        let after = command[start + word.len()..].chars().next();
        free(before) && free(after)
    })
}

/// The hint appended to a `bash` result when sudo failed and the root
/// terminal tool is installed: the command asks for sudo as a whole word,
/// the result carries sudo's failure marker "sudo:", and `run_as_root`
/// (the absolute path of the root-terminal entry point) exists. `None`
/// when the hint does not apply.
fn root_terminal_hint(command: &str, text: &str, run_as_root: &str) -> Option<String> {
    if !has_whole_word(command, "sudo") || !text.contains("sudo:") {
        return None;
    }
    if !Path::new(run_as_root).exists() {
        return None;
    }
    Some(format!(
        "[sudo does not work in this shell. To run a command as root: {run_as_root} \"one short reason\" \"the command, without sudo\", with sandbox_permissions danger-full-access and a justification. A window opens and the user types the password there. Send only the part that needs root, and do not redirect its output to a file: the output comes back to you.]"
    ))
}

#[cfg(test)]
mod packaged_or_rg_tests {
    use super::packaged_or_rg;
    use std::path::{Path, PathBuf};

    #[test]
    fn packaged_binary_used_when_it_exists() {
        // The test binary exists: the packaged choice wins.
        let exe = std::env::current_exe().expect("the test binary path exists");
        assert_eq!(packaged_or_rg(&exe), exe);
    }

    #[test]
    fn rg_when_the_packaged_file_does_not_exist() {
        assert_eq!(
            packaged_or_rg(Path::new("/no/such/dsh-ripgrep/rg")),
            PathBuf::from("rg")
        );
    }
}

#[cfg(test)]
mod root_terminal_hint_tests {
    use super::root_terminal_hint;

    #[test]
    fn hint_for_failed_sudo() {
        let command = "sudo systemctl restart nginx";
        let text = "sudo: a password is required";
        let hint = root_terminal_hint(command, text, "/tmp").expect("a hint for a failed sudo");
        assert!(hint.starts_with("[sudo does not work in this shell."));
        assert!(hint.contains("/tmp \"one short reason\""));
        assert!(hint.contains("sandbox_permissions danger-full-access and a justification"));
        assert!(hint.contains("Send only the part that needs root"));
        assert!(hint.ends_with("the output comes back to you.]"));
    }

    #[test]
    fn no_hint_without_a_sudo_failure() {
        // No sudo in the command, even though the text carries "sudo:".
        assert!(root_terminal_hint("systemctl restart nginx", "sudo: x", "/tmp").is_none());
        // The command only prints a file whose name holds the word sudo (not
        // a whole word) and the text has no "sudo:" marker.
        assert!(root_terminal_hint("cat sudo_notes.txt", "notes on sudo", "/tmp").is_none());
        // A failed sudo with no run_as_root installed: no hint.
        assert!(root_terminal_hint(
            "sudo apt update",
            "sudo: 1 incorrect password attempt",
            "/nonexistent/run_as_root"
        )
        .is_none());
    }
}
