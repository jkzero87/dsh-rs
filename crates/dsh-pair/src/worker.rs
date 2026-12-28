//! worker — what the model behind a pair does: write, review and fix.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::pair::Worker;
use crate::plan::Plan;
use crate::{Agent, Task};

/// The worker of a pair: one agent process per step, the prompts of the
/// house, and the verdict parser.
pub struct PairWorker {
    plan: Plan,
    bin: PathBuf,
    urls: [String; 2],
    home: PathBuf,
    limit: Option<Duration>,
}

impl PairWorker {
    /// The worker of one plan: `bin` runs the agents, `urls` are the URLs of
    /// the two agents, `home` holds the review diffs, `limit` bounds a step.
    pub fn new(
        _plan: &Plan,
        _bin: PathBuf,
        _urls: [String; 2],
        _home: PathBuf,
        _limit: Option<Duration>,
    ) -> PairWorker {
        todo!()
    }
}

impl Worker for PairWorker {
    fn write(&self, _agent: Agent, _copy: &Path, _task: &Task) -> Result<(), String> {
        todo!()
    }

    fn review(
        &self,
        _agent: Agent,
        _copy: &Path,
        _task: &Task,
        _diff: &str,
    ) -> Result<Option<String>, String> {
        todo!()
    }

    fn fix(&self, _agent: Agent, _copy: &Path, _task: &Task, _report: &str) -> Result<(), String> {
        todo!()
    }
}

/// The prompt of a write: the brief plus the rules of the house.
pub fn write_prompt(_brief: &str) -> String {
    todo!()
}

/// The prompt of a fix: the write prompt plus the report.
pub fn fix_prompt(_brief: &str, _report: &str) -> String {
    todo!()
}

/// The prompt of a review: the brief and the path of the diff.
pub fn review_prompt(_brief: &str, _diff_path: &str) -> String {
    todo!()
}

/// The verdict of a review answer: the last line rule, FAULTS.
pub fn review_verdict(_answer: &str) -> Result<Option<String>, String> {
    todo!()
}
