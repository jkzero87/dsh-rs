//! The session's background job registry and the three job tools.
//!
//! The piece "background commands": dsh's local job registry
//! (`packages/jobs/jobs-local/src/index.ts`) and the three generic job
//! controls (`packages/jobs/tool-jobs/src/index.ts`) in dsh-rs shape. Every
//! model-facing text is dsh's byte for byte; the findings behind the shapes
//! are in `scratch/jobs/notes.md` with their dsh file:line.
//!
//! Facts dsh keeps:
//!
//! * jobs belong to the session (the registry owner): an id is `bash-` plus
//!   the first 16 hex digits of a v4 uuid, at most [`MAX_ACTIVE_JOBS`]
//!   running+stopping jobs per owner, settled jobs stay until the session
//!   ends;
//! * every `bash` call — foreground included — registers its process as a
//!   job; a foreground call that settles inside its timeout removes the
//!   record silently (the model never saw the id), one that outlives the
//!   timeout is promoted and the tool answers with the promoted text;
//! * the registry logs `job/registered` and `job/settled` session events
//!   with dsh's payload shapes (jobs-local `recordSessionEvent`);
//! * `job_output` answers with the output since the previous read (the
//!   model cursor) plus the status line; a wait that times out leaves the
//!   job running and is not an error;
//! * the user's stop ends a wait and leaves the job running.
//!
//! The process side is the [`JobProcess`] trait: production runs
//! [`dsh_exec::spawn_background`]'s `BackgroundCommand`, the unit tests
//! inject a fake.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::bash_output;
use crate::local_tools::signal_name;
use crate::session_log::uuid_v4;

/// dsh's concurrency cap: running + stopping jobs per owner (jobs-local
/// `MAX_ACTIVE_JOBS`).
pub const MAX_ACTIVE_JOBS: usize = 10;

/// The refusal text when the cap is reached (jobs-local `start()`); a
/// foreground call refused at admission runs under the deadline kill instead
/// (tool-bash `index.ts`), a background call answers with it as an error.
pub const JOB_LIMIT_REACHED: &str = "background job limit reached for this owner (limit: 10); use job_kill to stop an unneeded job, wait for it to finish, then retry";

/// The default wait of `job_output` (tool-jobs `waitDefault`) and its cap
/// (`waitCap`): the wait is `min(timeout_ms ?? 30_000, 600_000)`.
const WAIT_DEFAULT_MS: u64 = 30_000;
const WAIT_CAP_MS: u64 = 600_000;

/// The three job tools, compact, in dsh's exact definition (the dsh snapshot
/// `scratch/plugin-cost/tools.json`, rendered in the asset's key shape).
/// They ride the request's tools array only when the session composes a
/// registry, between `grep` and `read` like dsh's alphabetical order.
pub const JOB_TOOLS_JSON: &str = concat!(
    "{\"type\":\"function\",\"function\":{\"name\":\"job_kill\",\"description\":\"Request cancellation of a running background job.\",\"parameters\":{\"type\":\"object\",\"properties\":{\"job_id\":{\"type\":\"string\",\"description\":\"Job id returned by the tool that started the background work.\"},\"reason\":{\"type\":\"string\",\"description\":\"Optional short reason, recorded in the log and forwarded to the job.\"}},\"required\":[\"job_id\"]}}},",
    "{\"type\":\"function\",\"function\":{\"name\":\"job_list\",\"description\":\"List your background jobs (running and finished) with their ids, kinds, and statuses.\",\"parameters\":{\"type\":\"object\",\"properties\":{}}}},",
    "{\"type\":\"function\",\"function\":{\"name\":\"job_output\",\"description\":\"Read a background job: output since the previous read for stream jobs, or the result of a finished final-output job.\",\"parameters\":{\"type\":\"object\",\"properties\":{\"job_id\":{\"type\":\"string\",\"description\":\"Job id returned by the tool that started the background work.\"},\"wait\":{\"type\":\"boolean\",\"description\":\"Block until the job finishes or the timeout expires; a timed-out wait leaves the job running. Defaults to false.\"},\"timeout_ms\":{\"type\":\"number\",\"description\":\"Max wait in milliseconds with wait: true. Defaults to and is capped by configuration.\"}},\"required\":[\"job_id\"]}}}",
);

/// Why a job ended, as dsh's `job/settled` event carries it (jobs-local
/// `settle`): the producer reported the exit, a kill landed, or the session
/// ended under the owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettleCause {
    Producer,
    Kill,
    Teardown,
}

impl SettleCause {
    fn as_str(self) -> &'static str {
        match self {
            SettleCause::Producer => "producer",
            SettleCause::Kill => "kill",
            SettleCause::Teardown => "teardown",
        }
    }
}

/// A job's status, dsh's wire vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Stopping,
    Completed,
    Killed,
    Failed,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Stopping => "stopping",
            JobStatus::Completed => "completed",
            JobStatus::Killed => "killed",
            JobStatus::Failed => "failed",
        }
    }

    /// True once the job can no longer change status (jobs-local
    /// `isTerminal`).
    pub fn is_terminal(self) -> bool {
        matches!(self, JobStatus::Completed | JobStatus::Killed | JobStatus::Failed)
    }
}

/// One settled process outcome, as the registry sees it: an exit code or a
/// terminating signal, `None` before the process settles.
#[derive(Debug, Clone, Copy)]
pub struct JobExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

/// One stream as the job tools and the bash render see it: the kept text
/// (the last [`dsh_exec::KEEP`] bytes), whether it was truncated, and the
/// spill file the full stream lives in.
pub struct JobCapture {
    pub text: String,
    pub truncated: bool,
    pub spill_path: Option<PathBuf>,
}

/// The process side of a job. Production is [`dsh_exec::BackgroundCommand`];
/// the unit tests inject a fake, so every registry fact below is testable
/// without a sandbox.
pub trait JobProcess {
    /// The total bytes written to each stream so far, stdout first.
    fn totals(&self) -> (u64, u64);
    /// The bytes of one stream between two offsets, clamped to what exists.
    fn read_stream(&self, stderr: bool, from: u64, to: u64) -> io::Result<Vec<u8>>;
    /// The kept text of one stream (the last [`dsh_exec::KEEP`] bytes).
    fn captured(&self, stderr: bool) -> JobCapture;
    /// The process outcome once it settled, `None` while it runs.
    fn try_exit(&mut self) -> io::Result<Option<JobExit>>;
    /// Block until the process settles or `timeout` passes; `None` on the
    /// deadline.
    fn wait_exit(&mut self, timeout: Duration) -> Option<JobExit>;
    /// Ask the process to stop (SIGTERM to the scope, then to the process
    /// itself so a kill right after the spawn is never lost). Takes `&mut
    /// self` so the production kill can check the child is still alive
    /// before signalling it.
    fn kill(&mut self);
    /// Escalated stop: SIGTERM, then SIGKILL, then the scope's own kill; the
    /// settled outcome when one is knowable.
    fn kill_escalated(&mut self) -> Option<JobExit>;
}

impl JobProcess for dsh_exec::BackgroundCommand {
    fn totals(&self) -> (u64, u64) {
        dsh_exec::BackgroundCommand::totals(self)
    }
    fn read_stream(&self, stderr: bool, from: u64, to: u64) -> io::Result<Vec<u8>> {
        dsh_exec::BackgroundCommand::read_stream(self, stderr, from, to)
    }
    fn captured(&self, stderr: bool) -> JobCapture {
        let captured = dsh_exec::BackgroundCommand::captured(self, stderr);
        JobCapture {
            text: captured.text,
            truncated: captured.truncated,
            spill_path: captured.spill_path,
        }
    }
    fn try_exit(&mut self) -> io::Result<Option<JobExit>> {
        Ok(
            dsh_exec::BackgroundCommand::poll(self)?
                .map(|status| exit_of(&status)),
        )
    }
    fn wait_exit(&mut self, timeout: Duration) -> Option<JobExit> {
        dsh_exec::BackgroundCommand::wait_timeout(self, timeout).as_ref().map(exit_of)
    }
    fn kill(&mut self) {
        dsh_exec::BackgroundCommand::kill(self);
    }
    fn kill_escalated(&mut self) -> Option<JobExit> {
        dsh_exec::BackgroundCommand::kill_escalated(self)
            .as_ref()
            .map(exit_of)
    }
}

/// The settled outcome of a process, as the registry records it.
fn exit_of(status: &std::process::ExitStatus) -> JobExit {
    let (code, signal) = dsh_exec::exit_pair(status);
    JobExit { code, signal }
}

/// One registered job: its identity, its lifecycle, the model cursor of each
/// stream, and the process.
struct JobRecord {
    id: String,
    /// The session owner the events carry (dsh's owner id).
    owner: String,
    /// The command as dsh's `job_list` label (tool-bash `jobIdentity`).
    label: String,
    /// The call that started the job, as dsh's event payload carries it.
    tool_call: Option<ToolCallRef>,
    started_at: u64,
    status: JobStatus,
    detail: Option<String>,
    /// The kill reason when `job_kill` carried one (jobs-local `killJob`).
    kill_reason: Option<String>,
    /// The settlement cause a kill request recorded (jobs-local
    /// `settleCause`): a job killed through the registry settles `kill`, a
    /// plain completion settles `producer`.
    settle_cause: Option<SettleCause>,
    /// The job was started confined: its settlement carries the sandbox
    /// denial notes when the kernel refused a write.
    confined: bool,
    /// The model cursor of each stream (jobs-local `modelCursor`).
    out_cursor: u64,
    err_cursor: u64,
    process: Box<dyn JobProcess>,
}

/// The `toolCall` payload of a job event (tool-bash `jobIdentity`).
#[derive(Debug, Clone)]
struct ToolCallRef {
    call_id: String,
    root_call_id: String,
}

/// One job as `job_list` shows it.
pub struct JobView {
    pub id: String,
    pub kind: &'static str,
    pub status: JobStatus,
    pub label: String,
}

/// One `job_output` read: the output since the previous read, whether any of
/// it was dropped from memory, and the job's current status line facts.
pub struct JobRead {
    pub stdout: String,
    pub stderr: String,
    /// Whether each stream's delta passed the bash keep cap ([`dsh_exec::KEEP`]):
    /// the text is the last [`dsh_exec::KEEP`] bytes (the bash tool's cut), and
    /// the file the full stream lives in rides along when one exists.
    pub stdout_truncated: bool,
    pub stdout_spill_path: Option<String>,
    pub stderr_truncated: bool,
    pub stderr_spill_path: Option<String>,
    pub lossy: bool,
    pub lossy_paths: Vec<String>,
    pub status: JobStatus,
    pub detail: Option<String>,
}

/// What a kill request answered (jobs-local `killJob`).
pub enum KillOutcome {
    Requested,
    AlreadyFinished(JobStatus),
}

/// A queued session event: dsh's `job/registered` and `job/settled` shapes,
/// held until the loop or the worker logs them.
pub struct JobEvent {
    pub ty: String,
    pub data: Value,
}

/// An unknown job id, as the job tools answer it.
pub struct UnknownJob(pub String);

/// The session's job registry: every job of the session, its events, and the
/// cap. One registry per session, shared with the session's tools; the
/// worker settles it between turns and while the session is idle, and ends
/// it when the session ends (dsh's `disposeOwned`).
pub struct JobRegistry {
    owner: String,
    jobs: Vec<JobRecord>,
    events: Vec<JobEvent>,
}

impl JobRegistry {
    /// A registry for one session owner (dsh's owner id is the agent's, which
    /// in dsh-rs is the session).
    pub fn new(owner: String) -> Self {
        JobRegistry {
            owner,
            jobs: Vec::new(),
            events: Vec::new(),
        }
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The running + stopping jobs: the ones the cap counts (jobs-local
    /// `start()`).
    pub fn active(&self) -> usize {
        self.jobs
            .iter()
            .filter(|job| !job.status.is_terminal())
            .count()
    }

    /// True while any job of the session is running or stopping.
    pub fn has_active(&self) -> bool {
        self.active() > 0
    }

    /// Register a started process as a job and log `job/registered` (jobs-local
    /// `start()` + `recordSessionEvent`). Refuses with
    /// [`JOB_LIMIT_REACHED`] at the cap. The id is `bash-` plus the first 16
    /// hex digits of a v4 uuid, retried on the (astronomical) collision.
    pub fn start(
        &mut self,
        process: Box<dyn JobProcess>,
        label: String,
        tool_call: Option<(String, String)>,
        confined: bool,
    ) -> Result<String, String> {
        if self.active() >= MAX_ACTIVE_JOBS {
            return Err(JOB_LIMIT_REACHED.to_string());
        }
        let id = loop {
            let id = match uuid_v4() {
                Some(uuid) => format!("bash-{}", &uuid.replace('-', "")[..16]),
                None => format!(
                    "bash-{}",
                    std::time::UNIX_EPOCH
                        .elapsed()
                        .map(|since| since.as_nanos())
                        .unwrap_or_default()
                ),
            };
            if !self.jobs.iter().any(|job| job.id == id) {
                break id;
            }
        };
        let started_at = now_ms();
        let record = JobRecord {
            id: id.clone(),
            owner: self.owner.clone(),
            label,
            tool_call: tool_call.map(|(call_id, root_call_id)| ToolCallRef {
                call_id,
                root_call_id,
            }),
            started_at,
            status: JobStatus::Running,
            detail: None,
            kill_reason: None,
            settle_cause: None,
            confined,
            out_cursor: 0,
            err_cursor: 0,
            process,
        };
        self.events.push(JobEvent {
            ty: "job/registered".to_string(),
            data: record_event_data(&record, started_at),
        });
        self.jobs.push(record);
        Ok(id)
    }

    /// Drop a record without an event (jobs-local `remove()`): the foreground
    /// call that settled inside its timeout takes its job with it, the model
    /// never saw the id.
    pub fn remove(&mut self, id: &str) {
        self.jobs.retain(|job| job.id != id);
    }

    /// Every job as `job_list` shows it, in registration order (dsh lists
    /// running and finished jobs together).
    pub fn list(&self) -> Vec<JobView> {
        self.jobs
            .iter()
            .map(|job| JobView {
                id: job.id.clone(),
                kind: "bash",
                status: job.status,
                label: job.label.clone(),
            })
            .collect()
    }

    /// Settle every job whose process exited since the last sweep (dsh's pump
    /// does this on a timer; dsh-rs sweeps at every tool call, at every turn
    /// end, and while the session is idle).
    pub fn sweep(&mut self) {
        let settled: Vec<(usize, JobExit)> = self
            .jobs
            .iter_mut()
            .enumerate()
            .filter(|(_, job)| !job.status.is_terminal())
            .filter_map(|(index, job)| match job.process.try_exit() {
                Ok(Some(exit)) => Some((index, exit)),
                _ => None,
            })
            .collect();
        for (index, exit) in settled {
            // A kill request recorded its cause on the job (jobs-local
            // `settleCause`); a plain completion settles `producer`.
            let cause = self.jobs[index]
                .settle_cause
                .unwrap_or(SettleCause::Producer);
            self.settle(index, exit, cause, true);
        }
    }

    /// One consuming read (jobs-local `readJob`): the output since the
    /// previous read advances the model cursor, and the job's current status
    /// rides along. A local bash job carries no result text — the settlement
    /// rides on the status line.
    pub fn read(&mut self, id: &str) -> Result<JobRead, UnknownJob> {
        self.sweep();
        let record = match self.jobs.iter_mut().find(|job| job.id == id) {
            Some(record) => record,
            None => return Err(UnknownJob(id.to_string())),
        };
        let (out_total, err_total) = record.process.totals();
        let read_one = |stderr: bool, from: u64, to: u64| -> Vec<u8> {
            record
                .process
                .read_stream(stderr, from, to)
                .unwrap_or_default()
        };
        let out_delta = read_one(false, record.out_cursor, out_total);
        let err_delta = read_one(true, record.err_cursor, err_total);
        record.out_cursor = out_total;
        record.err_cursor = err_total;
        // The bash cap on the delta (2026-12-31: one job_output result put
        // about 107,000 tokens in the conversation): the same limit and the
        // same way as the bash tool — the last [`dsh_exec::KEEP`] bytes stay,
        // and the file the full stream lives in is named when the delta
        // passed the cap. The spill file is the stream's own file, the one
        // `captured` names.
        let out_spill = (out_delta.len() > dsh_exec::KEEP)
            .then(|| record.process.captured(false).spill_path)
            .flatten();
        let err_spill = (err_delta.len() > dsh_exec::KEEP)
            .then(|| record.process.captured(true).spill_path)
            .flatten();
        let (stdout, stdout_truncated, stdout_spill) = cut_delta(&out_delta, out_spill);
        let (stderr, stderr_truncated, stderr_spill) = cut_delta(&err_delta, err_spill);
        // dsh's ring is lossy once bytes are evicted unread; dsh-rs keeps
        // every stream byte up to the spill cap, so a stream is lossy only
        // once it outgrew the cap (the file dropped the rest).
        let mut lossy_paths = Vec::new();
        let mut lossy = false;
        for (stderr, total) in [(false, out_total), (true, err_total)] {
            if total > dsh_exec::SPILL_MAX {
                lossy = true;
                if let Some(path) = record.process.captured(stderr).spill_path {
                    lossy_paths.push(path.to_string_lossy().into_owned());
                }
            }
        }
        Ok(JobRead {
            stdout,
            stderr,
            stdout_truncated,
            stdout_spill_path: stdout_spill,
            stderr_truncated,
            stderr_spill_path: stderr_spill,
            lossy,
            lossy_paths,
            status: record.status,
            detail: record.detail.clone(),
        })
    }

    /// The process outcome of one job without settling it: the foreground
    /// wait polls it (dsh-rs's `waitOnJob` stand-in for the registry's
    /// `wait`).
    pub fn peek_exit(&mut self, id: &str) -> Option<JobExit> {
        self.jobs
            .iter_mut()
            .find(|job| job.id == id)
            .and_then(|job| job.process.try_exit().ok().flatten())
    }

    /// The kept tails of a settled job's streams, for the foreground render
    /// (the result of a call that settled inside its timeout).
    pub fn capture_pair(&self, id: &str) -> (JobCapture, JobCapture) {
        let empty = || JobCapture {
            text: String::new(),
            truncated: false,
            spill_path: None,
        };
        match self.jobs.iter().find(|job| job.id == id) {
            Some(job) => (job.process.captured(false), job.process.captured(true)),
            None => (empty(), empty()),
        }
    }

    /// Block until the job settles, the timeout passes, or the user's stop
    /// flag is raised (jobs-local `waitJob`): a timed-out or stopped wait is
    /// not an error, the job keeps running.
    pub fn wait(
        &mut self,
        id: &str,
        timeout: Duration,
        stop: Option<&AtomicBool>,
    ) -> Result<(), UnknownJob> {
        let deadline = Instant::now() + timeout;
        loop {
            self.sweep();
            match self.jobs.iter().find(|job| job.id == id) {
                None => return Err(UnknownJob(id.to_string())),
                Some(job) if job.status.is_terminal() => return Ok(()),
                Some(_) if stop.is_some_and(|flag| flag.load(Ordering::SeqCst)) => return Ok(()),
                Some(_) if Instant::now() >= deadline => return Ok(()),
                Some(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    /// Request cancellation (jobs-local `killJob`): cancel first, then
    /// `stopping`, then the reason; a finished job answers `AlreadyFinished`
    /// with its status.
    pub fn kill(&mut self, id: &str, reason: Option<String>) -> Result<KillOutcome, UnknownJob> {
        self.sweep();
        let record = match self.jobs.iter_mut().find(|job| job.id == id) {
            Some(record) => record,
            None => return Err(UnknownJob(id.to_string())),
        };
        if record.status.is_terminal() {
            return Ok(KillOutcome::AlreadyFinished(record.status));
        }
        // dsh: cancel first so a throw leaves the lifecycle state unchanged;
        // last writer wins on the reason. The cause the settlement will carry
        // is `kill` (jobs-local `killJob` sets `settleCause`).
        record.process.kill();
        record.status = JobStatus::Stopping;
        record.settle_cause = Some(SettleCause::Kill);
        if let Some(reason) = reason {
            record.kill_reason = Some(reason);
        }
        Ok(KillOutcome::Requested)
    }

    /// End every job of the session (dsh's `cancelForTeardown` + `disposeOwned`
    /// on owner disposal): every live job is cancelled with the reason
    /// `owner disposed`, settled with the teardown cause, and dropped. The
    /// events are queued like every other settlement.
    pub fn teardown(&mut self) {
        let live: Vec<usize> = self
            .jobs
            .iter_mut()
            .enumerate()
            .filter(|(_, job)| !job.status.is_terminal())
            .map(|(index, _)| index)
            .collect();
        for index in live {
            let record = &mut self.jobs[index];
            record.kill_reason = Some("owner disposed".to_string());
            let outcome = record.process.kill_escalated();
            let exit = outcome.unwrap_or(JobExit {
                code: None,
                signal: Some(15),
            });
            self.settle(index, exit, SettleCause::Teardown, true);
        }
        self.jobs.clear();
    }

    /// Drain the queued session events (the loop and the worker log them).
    pub fn take_events(&mut self) -> Vec<JobEvent> {
        std::mem::take(&mut self.events)
    }

    /// Record the first terminal outcome of a job (jobs-local `settle`):
    /// first-wins, the process outcome maps like dsh's `processOutcome` (a
    /// signal is `killed`, an exit code is `completed` even when nonzero), the
    /// sandbox denial notes ride any outcome, the kill reason rides a killed
    /// settlement last, and `job/settled` is queued.
    fn settle(&mut self, index: usize, exit: JobExit, cause: SettleCause, producer_reported: bool) {
        let record = match self.jobs.get_mut(index) {
            Some(record) if !record.status.is_terminal() => record,
            _ => return,
        };
        // dsh's processOutcome (tool-bash/src/background.ts:54-68): a signal
        // is `killed`, an exit is `completed` with the exit code as detail; a
        // nonzero command exit is still `completed`, never `failed`.
        let (status, mut detail) = match exit.signal {
            Some(signal) => (
                JobStatus::Killed,
                format!("signal: {}", signal_name(signal)),
            ),
            None => (
                JobStatus::Completed,
                format!("exit code: {}", exit.code.unwrap_or(0)),
            ),
        };
        // The sandbox denial notes (dsh's processOutcome appends them to any
        // outcome): a confined job whose stderr carries the kernel's read-only
        // refusal carries the denial marker and the escalation hint.
        if record.confined && let Some(mode) = denial_mode_of(record.process.as_ref()) {
            detail = format!(
                "{detail}; {} {}",
                bash_output::sandbox_denial_marker(mode),
                bash_output::escalation_hint_marker()
            );
        }
        // The kill reason describes a kill that landed; a job that outran its
        // kill request keeps the producer detail alone (jobs-local `settle`).
        if status == JobStatus::Killed && let Some(reason) = &record.kill_reason {
            detail = format!("{detail}; {reason}");
        }
        record.status = status;
        record.detail = Some(detail.clone());
        let finished_at = now_ms();
        let mut data = record_event_data(record, record.started_at);
        data["finishedAt"] = json!(finished_at);
        data["status"] = json!(status.as_str());
        data["cause"] = json!(cause.as_str());
        data["producerReported"] = json!(producer_reported);
        if let Some(detail) = record.detail.clone() {
            data["detail"] = json!(detail);
        }
        self.events.push(JobEvent {
            ty: "job/settled".to_string(),
            data,
        });
    }
}

/// The `job/registered` and `job/settled` payload, dsh's key order
/// (jobs-local `recordSessionEvent`): jobId, owner, kind, label, startedAt,
/// then the tool call when there is one; a settlement appends finishedAt,
/// status, cause, producerReported and the detail.
fn record_event_data(record: &JobRecord, started_at: u64) -> Value {
    let mut data = json!({
        "jobId": record.id,
        "owner": record.owner,
        "kind": "bash",
        "label": record.label,
        "startedAt": started_at,
    });
    if let Some(tool_call) = &record.tool_call {
        data["toolCall"] = json!({
            "callId": tool_call.call_id,
            "rootCallId": tool_call.root_call_id,
        });
    }
    data
}

/// Milliseconds since the epoch, as dsh's `startedAt`/`finishedAt` are.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default()
}

/// The sandbox denial mode of a settled job's streams: the confined-run rule
/// (piece 8 step 12) on the kept tail of stderr.
fn denial_mode_of(process: &dyn JobProcess) -> Option<&'static str> {
    let err_total = process.totals().1;
    let from = err_total.saturating_sub(dsh_exec::KEEP as u64);
    let tail = process.read_stream(true, from, err_total).unwrap_or_default();
    let text = String::from_utf8_lossy(&tail).to_lowercase();
    text.contains("read-only file system").then_some(crate::escalation::EFFECTIVE_MODE)
}

/// One job tool call: dsh's byte-exact answer and error flag. The three
/// tools share the registry of the session; `arguments` is the raw call
/// arguments.
pub fn job_tool(
    name: &str,
    arguments: &str,
    jobs: &mut JobRegistry,
    stop: Option<&AtomicBool>,
) -> (String, bool) {
    match name {
        "job_output" => job_output(arguments, jobs, stop),
        "job_list" => job_list(jobs),
        "job_kill" => job_kill(arguments, jobs),
        other => (
            format!("Error: tool \"{other}\" is not available in dsh-rs yet"),
            true,
        ),
    }
}

/// `job_output`: validate (dsh's schema messages), wait when asked, read, and
/// render the delta plus the status line (tool-jobs `render`).
fn job_output(
    arguments: &str,
    jobs: &mut JobRegistry,
    stop: Option<&AtomicBool>,
) -> (String, bool) {
    let args = match parse_args(arguments) {
        Ok(args) => args,
        Err(message) => return (message, true),
    };
    let job_id = match job_id_arg(&args) {
        Ok(job_id) => job_id,
        Err(message) => return (message, true),
    };
    let wait = match args.get("wait") {
        None => false,
        Some(Value::Bool(wait)) => *wait,
        Some(_) => {
            return (
                "Error: invalid arguments: \"wait\" must be a boolean".to_string(),
                true,
            )
        }
    };
    let timeout_ms = match args.get("timeout_ms") {
        None => None,
        Some(value) => match value.as_f64() {
            Some(number) if number.is_finite() && number > 0.0 => Some(number),
            _ => {
                return (
                    format!(
                        "Error: invalid arguments: invalid timeout_ms: expected a positive number of milliseconds, got {}",
                        json_shown(value)
                    ),
                    true,
                )
            }
        },
    };
    let wait_ms = timeout_ms.unwrap_or(WAIT_DEFAULT_MS as f64).min(WAIT_CAP_MS as f64) as u64;
    if wait {
        // A timed-out wait is not an error: the job keeps running and the
        // read below renders its live status (tool-jobs `wait` + `read`).
        let _ = jobs.wait(&job_id, Duration::from_millis(wait_ms), stop);
    }
    match jobs.read(&job_id) {
        Ok(read) => (render_job_output(&read), false),
        Err(UnknownJob(id)) => (format!("Error: unknown job {id}"), true),
    }
}

/// `job_list`: every job of the session, or dsh's empty text.
fn job_list(jobs: &mut JobRegistry) -> (String, bool) {
    jobs.sweep();
    let listed = jobs.list();
    if listed.is_empty() {
        return ("(no background jobs)".to_string(), false);
    }
    let lines = listed
        .iter()
        .map(|job| {
            format!(
                "{} [{}] {} — {}",
                job.id,
                job.kind,
                job.status.as_str(),
                job.label
            )
        })
        .collect::<Vec<_>>();
    (lines.join("\n"), false)
}

/// `job_kill`: request cancellation, or report the finished job as dsh does.
fn job_kill(arguments: &str, jobs: &mut JobRegistry) -> (String, bool) {
    let args = match parse_args(arguments) {
        Ok(args) => args,
        Err(message) => return (message, true),
    };
    let job_id = match job_id_arg(&args) {
        Ok(job_id) => job_id,
        Err(message) => return (message, true),
    };
    let reason = match args.get("reason") {
        None => None,
        Some(Value::String(reason)) => Some(reason.clone()),
        Some(_) => {
            return (
                "Error: invalid arguments: \"reason\" must be a string".to_string(),
                true,
            )
        }
    };
    match jobs.kill(&job_id, reason) {
        Ok(KillOutcome::Requested) => (format!("requested cancellation of job {job_id}"), false),
        Ok(KillOutcome::AlreadyFinished(status)) => {
            // The already-finished answer carries the job's status line; the
            // registry keeps settled jobs, so the detail rides the record.
            let line = match jobs.read(&job_id) {
                Ok(read) => status_line(read.status, read.detail.as_deref()),
                Err(_) => status_line(status, None),
            };
            (format!("job {job_id} had already finished {line}"), false)
        }
        Err(UnknownJob(id)) => (format!("Error: unknown job {id}"), true),
    }
}

/// Parse the call's arguments as one JSON object; a failure is invalid
/// arguments for the model (the same text as every other tool).
fn parse_args(arguments: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(arguments)
        .map_err(|error| format!("Error: invalid arguments: {error}"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("Error: invalid arguments: arguments must be a JSON object".to_string())
    }
}

/// The `job_id` argument: present, a string, non-empty — dsh's schema
/// messages and `validateJobId` in that order.
fn job_id_arg(args: &Value) -> Result<String, String> {
    match args.get("job_id") {
        None => Err(
            "Error: invalid arguments: missing required property \"job_id\"".to_string(),
        ),
        Some(Value::String(job_id)) if !job_id.is_empty() => Ok(job_id.clone()),
        Some(Value::String(_)) => Err(
            "Error: invalid arguments: invalid job_id: expected a non-empty string, got \"\""
                .to_string(),
        ),
        Some(_) => Err("Error: invalid arguments: \"job_id\" must be a string".to_string()),
    }
}

/// A JSON value as `JSON.stringify` shows it, for the invalid-argument texts.
fn json_shown(value: &Value) -> String {
    match value {
        Value::String(text) => format!("\"{text}\""),
        other => other.to_string(),
    }
}

/// The bracketed status line (tool-jobs `statusLine`).
pub fn status_line(status: JobStatus, detail: Option<&str>) -> String {
    match detail {
        Some(detail) if !detail.is_empty() => {
            format!("[status: {}, {}]", status.as_str(), detail)
        }
        _ => format!("[status: {}]", status.as_str()),
    }
}

/// Render one `job_output` answer (tool-jobs `render`): the delta text — the
/// output since the previous read, stderr under its `[stderr]` marker, the
/// dropped-output notice when a stream outgrew memory — or `(no new output)`,
/// then the status line.
pub fn render_job_output(read: &JobRead) -> String {
    let body = delta_text(read);
    let text = if body.is_empty() {
        "(no new output)".to_string()
    } else {
        body
    };
    let separator = if text.ends_with('\n') { "" } else { "\n" };
    format!(
        "{text}{separator}{}",
        status_line(read.status, read.detail.as_deref())
    )
}

/// One stream's delta cut to the bash keep cap: the last [`dsh_exec::KEEP`]
/// bytes — the same cut the bash capture makes — and the file the full
/// stream lives in, named when the delta passed the cap.
fn cut_delta(delta: &[u8], spill_path: Option<PathBuf>) -> (String, bool, Option<String>) {
    if delta.len() <= dsh_exec::KEEP {
        return (String::from_utf8_lossy(delta).into_owned(), false, None);
    }
    let from = delta.len() - dsh_exec::KEEP;
    (
        String::from_utf8_lossy(&delta[from..]).into_owned(),
        true,
        spill_path.map(|path| path.to_string_lossy().into_owned()),
    )
}

/// The delta text of one read (tool-jobs `renderModelDelta`): stdout, then
/// stderr under its `[stderr]` marker, then the dropped-output notice naming
/// the spill files when a stream outgrew memory. Each stream rides through
/// the bash tool's own cut rendering ([`bash_output::push_stream`]), so a
/// delta over the keep cap carries the same truncation note a bash result
/// does.
fn delta_text(read: &JobRead) -> String {
    let mut body = String::new();
    bash_output::push_stream(
        &mut body,
        &bash_output::Stream {
            text: &read.stdout,
            truncated: read.stdout_truncated,
            spill_path: read.stdout_spill_path.as_deref(),
        },
    );
    if !read.stderr.is_empty() || read.stderr_truncated {
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str("[stderr]\n");
        bash_output::push_stream(
            &mut body,
            &bash_output::Stream {
                text: &read.stderr,
                truncated: read.stderr_truncated,
                spill_path: read.stderr_spill_path.as_deref(),
            },
        );
    }
    if read.lossy {
        let paths = if read.lossy_paths.is_empty() {
            "(unavailable)".to_string()
        } else {
            read.lossy_paths.join(", ")
        };
        let notice = format!("[some output was dropped from memory; full output: {paths}]");
        let separator = if !body.is_empty() && !body.ends_with('\n') {
            "\n"
        } else {
            ""
        };
        body.push_str(separator);
        body.push_str(&notice);
    }
    body
}

/// The promoted-call text (tool-bash `renderPromoted`): the output captured
/// so far — one consuming read taken at the wait's expiry, so `job_output`
/// continues exactly after it — then the still-running marker.
pub fn render_promoted(output: &str, timeout_ms: u64, job_id: &str) -> String {
    let body = if output.is_empty() {
        String::new()
    } else if output.ends_with('\n') {
        output.to_string()
    } else {
        format!("{output}\n")
    };
    format!(
        "{body}[still running after {timeout_ms}ms; moved to background job {job_id}]"
    )
}

/// The kept-tail text of a job's streams for the promoted render: the output
/// produced so far, one consuming read taken at the wait's expiry (tool-bash
/// `index.ts`), rendered like a `job_output` delta.
pub fn promoted_output(jobs: &mut JobRegistry, job_id: &str) -> String {
    match jobs.read(job_id) {
        Ok(read) => delta_text(&read),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    // -------------------------------------------------------------------------
    // The fake process
    // -------------------------------------------------------------------------

    /// The fake's state, shared with the test: output grows and the job
    /// settles between registry calls, exactly like a real producer.
    #[derive(Default)]
    struct FakeState {
        out: Vec<u8>,
        err: Vec<u8>,
        exit: Option<JobExit>,
        killed: bool,
    }

    /// The fake process: every fact the registry asks comes from the shared
    /// state, so a test drives the lifecycle without a sandbox.
    #[derive(Default)]
    struct FakeProcess {
        state: Rc<RefCell<FakeState>>,
    }

    impl JobProcess for FakeProcess {
        fn totals(&self) -> (u64, u64) {
            let state = self.state.borrow();
            (state.out.len() as u64, state.err.len() as u64)
        }
        fn read_stream(&self, stderr: bool, from: u64, to: u64) -> io::Result<Vec<u8>> {
            let state = self.state.borrow();
            let bytes = if stderr { &state.err } else { &state.out };
            let from = (from as usize).min(bytes.len());
            let to = (to as usize).min(bytes.len());
            Ok(bytes[from..to].to_vec())
        }
        fn captured(&self, stderr: bool) -> JobCapture {
            let state = self.state.borrow();
            let bytes = if stderr { &state.err } else { &state.out };
            // The production shape: the last KEEP bytes, `truncated` when
            // the stream passed KEEP, and a spill file naming the full
            // stream when it was truncated.
            let total = bytes.len();
            let keep_from = total.saturating_sub(dsh_exec::KEEP);
            JobCapture {
                text: String::from_utf8_lossy(&bytes[keep_from..]).into_owned(),
                truncated: total > dsh_exec::KEEP,
                spill_path: (total > dsh_exec::KEEP)
                    .then(|| std::env::temp_dir().join(format!("fake-spill-{}", total))),
            }
        }
        fn try_exit(&mut self) -> io::Result<Option<JobExit>> {
            Ok(self.state.borrow().exit)
        }
        fn wait_exit(&mut self, timeout: Duration) -> Option<JobExit> {
            let deadline = Instant::now() + timeout;
            loop {
                if let Some(exit) = self.state.borrow().exit {
                    return Some(exit);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        fn kill(&mut self) {
            self.state.borrow_mut().killed = true;
        }
        fn kill_escalated(&mut self) -> Option<JobExit> {
            let mut state = self.state.borrow_mut();
            state.killed = true;
            if state.exit.is_none() {
                state.exit = Some(JobExit {
                    code: None,
                    signal: Some(15),
                });
            }
            state.exit
        }
    }

    fn registry() -> JobRegistry {
        JobRegistry::new("session-1".to_string())
    }

    /// Start one fake job and hand the test its state.
    fn start_fake(
        jobs: &mut JobRegistry,
        label: &str,
    ) -> (String, Rc<RefCell<FakeState>>) {
        let state = Rc::new(RefCell::new(FakeState::default()));
        let process = FakeProcess {
            state: Rc::clone(&state),
        };
        let id = jobs
            .start(Box::new(process), label.to_string(), None, false)
            .expect("under the cap");
        (id, state)
    }

    fn settle_now(state: &Rc<RefCell<FakeState>>, code: i32) {
        state.borrow_mut().exit = Some(JobExit {
            code: Some(code),
            signal: None,
        });
    }

    fn kill_now(state: &Rc<RefCell<FakeState>>) {
        state.borrow_mut().exit = Some(JobExit {
            code: None,
            signal: Some(15),
        });
    }

    fn output_args(id: &str) -> String {
        format!(r#"{{"job_id":"{id}"}}"#)
    }

    // -------------------------------------------------------------------------
    // Registration and the event payloads
    // -------------------------------------------------------------------------

    #[test]
    fn a_started_job_logs_job_registered_in_dshs_shape() {
        let mut jobs = registry();
        let (id, _state) = start_fake(&mut jobs, "sleep 60");
        // dsh's id: `bash-` plus the first 16 hex digits of a v4 uuid.
        assert!(id.starts_with("bash-"), "id: {id}");
        assert_eq!(id.len(), "bash-".len() + 16);
        let events = jobs.take_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].ty, "job/registered");
        let data = &events[0].data;
        assert_eq!(data["jobId"], id);
        assert_eq!(data["owner"], "session-1");
        assert_eq!(data["kind"], "bash");
        assert_eq!(data["label"], "sleep 60");
        assert!(data["startedAt"].as_u64().is_some());
        // The key order dsh records it in (jobs-local `recordSessionEvent`).
        let keys: Vec<&str> = data
            .as_object()
            .expect("object")
            .keys()
            .map(|key| key.as_str())
            .collect();
        assert_eq!(keys, ["jobId", "owner", "kind", "label", "startedAt"]);
    }

    #[test]
    fn the_settled_event_carries_dshs_fields_in_order() {
        let mut jobs = registry();
        let state = Rc::new(RefCell::new(FakeState::default()));
        let process = FakeProcess {
            state: Rc::clone(&state),
        };
        let id = jobs
            .start(
                Box::new(process),
                "echo hi".to_string(),
                Some(("call-1".to_string(), "root-1".to_string())),
                false,
            )
            .expect("under the cap");
        state.borrow_mut().out = b"hi\n".to_vec();
        settle_now(&state, 0);
        jobs.sweep();
        let events = jobs.take_events();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].ty, "job/settled");
        let data = &events[1].data;
        assert_eq!(data["jobId"], id);
        assert_eq!(data["toolCall"]["callId"], "call-1");
        assert_eq!(data["toolCall"]["rootCallId"], "root-1");
        assert!(data["finishedAt"].as_u64().is_some());
        assert_eq!(data["status"], "completed");
        assert_eq!(data["cause"], "producer");
        assert_eq!(data["producerReported"], true);
        assert_eq!(data["detail"], "exit code: 0");
        let keys: Vec<&str> = data
            .as_object()
            .expect("object")
            .keys()
            .map(|key| key.as_str())
            .collect();
        assert_eq!(
            keys,
            [
                "jobId",
                "owner",
                "kind",
                "label",
                "startedAt",
                "toolCall",
                "finishedAt",
                "status",
                "cause",
                "producerReported",
                "detail"
            ]
        );
    }

    // -------------------------------------------------------------------------
    // job_output: start + wait, read while running, a failing job
    // -------------------------------------------------------------------------

    #[test]
    fn job_output_waits_and_reads_the_output() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "echo hello");
        state.borrow_mut().out = b"hello\n".to_vec();
        settle_now(&state, 0);
        let args = format!(r#"{{"job_id":"{id}","wait":true}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(!is_error);
        assert_eq!(text, "hello\n[status: completed, exit code: 0]");
    }

    #[test]
    fn reading_a_running_job_shows_its_delta_and_then_nothing_new() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "run");
        state.borrow_mut().out = b"partial".to_vec();
        let (text, is_error) = job_tool("job_output", &output_args(&id), &mut jobs, None);
        assert!(!is_error);
        assert_eq!(text, "partial\n[status: running]");
        // The second read: the cursor advanced, nothing new arrived.
        let (text, is_error) = job_tool("job_output", &output_args(&id), &mut jobs, None);
        assert!(!is_error);
        assert_eq!(text, "(no new output)\n[status: running]");
    }

    #[test]
    fn a_failing_job_reports_its_exit_code_as_completed() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "false");
        settle_now(&state, 3);
        let args = format!(r#"{{"job_id":"{id}","wait":true}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(!is_error);
        // dsh: a nonzero command exit is `completed`, never `failed`.
        assert_eq!(text, "(no new output)\n[status: completed, exit code: 3]");
    }

    #[test]
    fn stderr_rides_under_its_marker() {
        let read = JobRead {
            stdout: "out\n".to_string(),
            stderr: "err\n".to_string(),
            stdout_truncated: false,
            stdout_spill_path: None,
            stderr_truncated: false,
            stderr_spill_path: None,
            lossy: false,
            lossy_paths: Vec::new(),
            status: JobStatus::Running,
            detail: None,
        };
        assert_eq!(
            render_job_output(&read),
            "out\n[stderr]\nerr\n[status: running]"
        );
    }

    #[test]
    fn a_lossy_stream_names_its_spill_file() {
        let read = JobRead {
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stdout_spill_path: None,
            stderr_truncated: false,
            stderr_spill_path: None,
            lossy: true,
            lossy_paths: vec!["/tmp/spill-1".to_string()],
            status: JobStatus::Running,
            detail: None,
        };
        assert_eq!(
            render_job_output(&read),
            "[some output was dropped from memory; full output: /tmp/spill-1]\n[status: running]"
        );
        let read = JobRead {
            lossy_paths: Vec::new(),
            ..read
        };
        assert_eq!(
            render_job_output(&read),
            "[some output was dropped from memory; full output: (unavailable)]\n[status: running]"
        );
    }

    #[test]
    fn a_timed_out_wait_is_not_an_error() {
        let mut jobs = registry();
        let (id, _state) = start_fake(&mut jobs, "sleep 60");
        let args = format!(r#"{{"job_id":"{id}","wait":true,"timeout_ms":60}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(!is_error);
        // The job keeps running: the read renders its live status.
        assert_eq!(text, "(no new output)\n[status: running]");
    }

    #[test]
    fn a_stop_ends_the_wait_of_job_output_and_leaves_the_job_running() {
        let mut jobs = registry();
        let (id, _state) = start_fake(&mut jobs, "sleep 60");
        let stop = Arc::new(AtomicBool::new(false));
        let stopger = Arc::clone(&stop);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stopger.store(true, Ordering::SeqCst);
        });
        let args = format!(r#"{{"job_id":"{id}","wait":true,"timeout_ms":20000}}"#);
        let started = Instant::now();
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, Some(&stop));
        // The wait ends with the stop, like a timed-out one: no error, and
        // the job keeps running.
        assert!(started.elapsed() < Duration::from_secs(5), "wait took {:?}", started.elapsed());
        assert!(!is_error);
        assert!(text.ends_with("[status: running]"), "text: {text}");
    }

    // -------------------------------------------------------------------------
    // The bash cap on a read (2026-12-31: one job_output result put about
    // 107,000 tokens in the conversation)
    // -------------------------------------------------------------------------

    /// A job whose output is far over the keep cap: `job_output` answers
    /// within the bash limit — the last [`dsh_exec::KEEP`] bytes — and names
    /// the file the full output lives in, with the bash tool's own note.
    #[test]
    fn job_output_cuts_a_long_delta_to_the_bash_limit_and_names_the_full_file() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "big output");
        let filler = "x".repeat(dsh_exec::KEEP + 5_000);
        state.borrow_mut().out = filler.into_bytes();
        settle_now(&state, 0);
        let args = format!(r#"{{"job_id":"{id}","wait":true}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(!is_error);
        // The answer stays within the bash limit: the kept tail plus the
        // note plus the status line, and nothing of the dropped head.
        assert!(
            text.len() <= dsh_exec::KEEP + 256,
            "the answer is over the bash limit: {} bytes",
            text.len()
        );
        // The kept tail: the last KEEP bytes, and the note after them.
        assert!(
            text.starts_with(&"x".repeat(dsh_exec::KEEP)),
            "the answer must keep the tail"
        );
        assert_eq!(
            text.as_bytes()[dsh_exec::KEEP],
            b'\n',
            "the note starts a line of its own after the tail"
        );
        // The note names the file the full output lives in.
        let spill = std::env::temp_dir().join(format!("fake-spill-{}", dsh_exec::KEEP + 5_000));
        assert!(
            text.contains(&format!(
                "[output truncated; full output: {}]",
                spill.display()
            )),
            "the answer must name the full file: {text}"
        );
        assert!(text.ends_with("[status: completed, exit code: 0]"));
    }

    /// The same cut on the output a wait's expiry promotes into the
    /// conversation: `promoted_output` is one consuming read, so it answers
    /// within the bash limit too.
    #[test]
    fn the_promoted_output_is_cut_to_the_bash_limit_too() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "big output");
        let filler = "x".repeat(dsh_exec::KEEP + 5_000);
        state.borrow_mut().out = filler.into_bytes();
        let output = promoted_output(&mut jobs, &id);
        assert!(
            output.len() <= dsh_exec::KEEP + 256,
            "the promoted output is over the bash limit: {} bytes",
            output.len()
        );
        assert!(
            output.starts_with(&"x".repeat(dsh_exec::KEEP)),
            "the promoted output must keep the tail"
        );
        let spill = std::env::temp_dir().join(format!("fake-spill-{}", dsh_exec::KEEP + 5_000));
        assert!(
            output.contains(&format!(
                "[output truncated; full output: {}]",
                spill.display()
            )),
            "the promoted output must name the full file: {output}"
        );
    }

    /// A delta within the cap rides through untouched: no note, no cut.
    #[test]
    fn a_read_within_the_cap_is_untouched() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "small output");
        state.borrow_mut().out = b"hello\n".to_vec();
        let read = match jobs.read(&id) {
            Ok(read) => read,
            Err(_) => panic!("the job exists"),
        };
        assert!(!read.stdout_truncated);
        assert!(read.stdout_spill_path.is_none());
        assert_eq!(read.stdout, "hello\n");
        let text = render_job_output(&read);
        assert!(!text.contains("truncated"), "no cut note: {text}");
    }

    // -------------------------------------------------------------------------
    // job_kill: stop, already finished, unknown
    // -------------------------------------------------------------------------

    #[test]
    fn kill_requests_cancellation_and_the_settlement_carries_the_reason() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "sleep 60");
        let args = format!(r#"{{"job_id":"{id}","reason":"no longer needed"}}"#);
        let (text, is_error) = job_tool("job_kill", &args, &mut jobs, None);
        assert!(!is_error);
        assert_eq!(text, format!("requested cancellation of job {id}"));
        assert!(state.borrow().killed, "the kill reached the process");
        // The process dies by SIGTERM: the settlement carries signal + reason,
        // and the cause is `kill` (jobs-local `settleCause`).
        kill_now(&state);
        jobs.sweep();
        let events = jobs.take_events();
        let settled = events
            .iter()
            .find(|event| event.ty == "job/settled")
            .expect("settled event");
        assert_eq!(settled.data["status"], "killed");
        assert_eq!(settled.data["cause"], "kill");
        assert_eq!(
            settled.data["detail"],
            "signal: SIGTERM; no longer needed"
        );
        let (text, is_error) = job_tool("job_output", &output_args(&id), &mut jobs, None);
        assert!(!is_error);
        assert_eq!(
            text,
            "(no new output)\n[status: killed, signal: SIGTERM; no longer needed]"
        );
    }

    #[test]
    fn killing_a_finished_job_reports_it_already_finished() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "true");
        settle_now(&state, 0);
        jobs.sweep();
        let args = format!(r#"{{"job_id":"{id}"}}"#);
        let (text, is_error) = job_tool("job_kill", &args, &mut jobs, None);
        assert!(!is_error);
        assert_eq!(
            text,
            format!("job {id} had already finished [status: completed, exit code: 0]")
        );
    }

    // -------------------------------------------------------------------------
    // job_list
    // -------------------------------------------------------------------------

    #[test]
    fn job_list_shows_every_job_with_its_status() {
        let mut jobs = registry();
        let (id_one, _state_one) = start_fake(&mut jobs, "one");
        let (id_two, state_two) = start_fake(&mut jobs, "two");
        settle_now(&state_two, 0);
        jobs.sweep();
        let (text, is_error) = job_tool("job_list", "{}", &mut jobs, None);
        assert!(!is_error);
        // dsh's line: `${id} [${kind}] ${status} — ${label}`, em dash.
        assert_eq!(
            text,
            format!("{id_one} [bash] running — one\n{id_two} [bash] completed — two")
        );
    }

    #[test]
    fn job_list_of_an_empty_session_says_so() {
        let mut jobs = registry();
        let (text, is_error) = job_tool("job_list", "{}", &mut jobs, None);
        assert!(!is_error);
        assert_eq!(text, "(no background jobs)");
    }

    // -------------------------------------------------------------------------
    // The cap and teardown
    // -------------------------------------------------------------------------

    #[test]
    fn the_cap_refuses_the_eleventh_job_and_a_settlement_frees_a_slot() {
        let mut jobs = registry();
        let mut states = Vec::new();
        for _ in 0..MAX_ACTIVE_JOBS {
            let (_id, state) = start_fake(&mut jobs, "job");
            states.push(state);
        }
        let state = Rc::new(RefCell::new(FakeState::default()));
        let error = jobs
            .start(
                Box::new(FakeProcess {
                    state: Rc::clone(&state),
                }),
                "eleventh".to_string(),
                None,
                false,
            )
            .expect_err("over the cap");
        assert_eq!(error, JOB_LIMIT_REACHED);
        // Settling one job frees the slot.
        settle_now(&states[0], 0);
        jobs.sweep();
        let id = jobs
            .start(
                Box::new(FakeProcess {
                    state: Rc::clone(&state),
                }),
                "eleventh".to_string(),
                None,
                false,
            )
            .expect("a slot freed");
        assert!(id.starts_with("bash-"));
    }

    #[test]
    fn teardown_kills_and_settles_every_job_of_the_session() {
        let mut jobs = registry();
        let (id_one, _state_one) = start_fake(&mut jobs, "one");
        let (id_two, _state_two) = start_fake(&mut jobs, "two");
        jobs.take_events();
        jobs.teardown();
        let events = jobs.take_events();
        assert_eq!(events.len(), 2);
        for event in &events {
            assert_eq!(event.ty, "job/settled");
            assert_eq!(event.data["status"], "killed");
            assert_eq!(event.data["cause"], "teardown");
            assert_eq!(event.data["detail"], "signal: SIGTERM; owner disposed");
        }
        // The session's list is empty afterwards.
        let (text, _is_error) = job_tool("job_list", "{}", &mut jobs, None);
        assert_eq!(text, "(no background jobs)");
        // And the ids are gone: a read answers unknown.
        let (text, is_error) = job_tool("job_output", &output_args(&id_one), &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, format!("Error: unknown job {id_one}"));
        let (text, is_error) = job_tool("job_output", &output_args(&id_two), &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, format!("Error: unknown job {id_two}"));
    }

    // -------------------------------------------------------------------------
    // The validation and error texts, byte for byte
    // -------------------------------------------------------------------------

    #[test]
    fn the_job_tools_answer_dshs_validation_errors() {
        let mut jobs = registry();
        let cases = [
            (
                "job_output",
                "{}",
                "Error: invalid arguments: missing required property \"job_id\"",
            ),
            (
                "job_output",
                r#"{"job_id":""}"#,
                "Error: invalid arguments: invalid job_id: expected a non-empty string, got \"\"",
            ),
            (
                "job_output",
                r#"{"job_id":5}"#,
                "Error: invalid arguments: \"job_id\" must be a string",
            ),
            (
                "job_output",
                r#"not json"#,
                "Error: invalid arguments:",
            ),
        ];
        for (tool, args, prefix) in cases {
            let (text, is_error) = job_tool(tool, args, &mut jobs, None);
            assert!(is_error, "{tool} {args}");
            assert!(text.starts_with(prefix), "{tool} {args}: {text}");
        }
        let (id, _state) = start_fake(&mut jobs, "run");
        let args = format!(r#"{{"job_id":"{id}","wait":"yes"}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, "Error: invalid arguments: \"wait\" must be a boolean");
        let args = format!(r#"{{"job_id":"{id}","timeout_ms":0}}"#);
        let (text, is_error) = job_tool("job_output", &args, &mut jobs, None);
        assert!(is_error);
        assert_eq!(
            text,
            "Error: invalid arguments: invalid timeout_ms: expected a positive number of milliseconds, got 0"
        );
        let args = format!(r#"{{"job_id":"{id}","reason":5}}"#);
        let (text, is_error) = job_tool("job_kill", &args, &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, "Error: invalid arguments: \"reason\" must be a string");
        let (text, is_error) = job_tool("job_output", r#"{"job_id":"bash-0000000000000000"}"#, &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, "Error: unknown job bash-0000000000000000");
        let (text, is_error) = job_tool("job_kill", r#"{"job_id":"bash-0000000000000000"}"#, &mut jobs, None);
        assert!(is_error);
        assert_eq!(text, "Error: unknown job bash-0000000000000000");
    }

    // -------------------------------------------------------------------------
    // The promoted text
    // -------------------------------------------------------------------------

    #[test]
    fn the_promoted_text_matches_dsh() {
        // dsh: the output captured so far, one newline when it lacks one,
        // then the still-running marker.
        assert_eq!(
            render_promoted("partial", 5000, "bash-abc"),
            "partial\n[still running after 5000ms; moved to background job bash-abc]"
        );
        assert_eq!(
            render_promoted("partial\n", 5000, "bash-abc"),
            "partial\n[still running after 5000ms; moved to background job bash-abc]"
        );
        assert_eq!(
            render_promoted("", 5000, "bash-abc"),
            "[still running after 5000ms; moved to background job bash-abc]"
        );
    }

    #[test]
    fn the_promoted_output_is_one_consuming_read() {
        let mut jobs = registry();
        let (id, state) = start_fake(&mut jobs, "run");
        state.borrow_mut().out = b"first\n".to_vec();
        assert_eq!(promoted_output(&mut jobs, &id), "first\n");
        // The read consumed: the next one sees nothing new.
        state.borrow_mut().out = b"first\nsecond\n".to_vec();
        assert_eq!(promoted_output(&mut jobs, &id), "second\n");
    }
}