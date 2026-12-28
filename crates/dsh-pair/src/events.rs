//! events — the terminal line and the JSON line of every event of the run.

use std::path::Path;
use std::time::Instant;

use crate::pair::Event;

/// The sink of the run: one line per event on the terminal and one JSON line
/// per event in home/events.jsonl.
pub fn sink(_home: &Path, _start: Instant) -> impl Fn(&Event) + Sync {
    |_| todo!()
}
