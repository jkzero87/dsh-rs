//! events — the terminal line and the JSON line of every event of the run.

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::pair::Event;
use crate::Agent;

/// The sink of the run: for each event, one line on the terminal — the
/// minute, the agent, the step, whether the step starts or ends, and the
/// title — and the same event as one JSON line appended to
/// home/events.jsonl, with the event's own agent, step, started, id and
/// title. One line per event, in order, appended. The home folder is made
/// when it is missing. A line that cannot be written to the file is one
/// warning on stderr, the first time only, and the run goes on. The
/// closure is Sync: the threads of the run share it.
pub fn sink(home: &Path, start: Instant) -> impl Fn(&Event) + Sync {
    let home = home.to_path_buf();
    let state = Arc::new(Mutex::new(open(&home)));
    move |event: &Event| {
        let minute = start.elapsed().as_secs_f64() / 60.0;
        let agent = match event.agent {
            Agent::A => "A",
            Agent::B => "B",
        };
        let what = event.what.word();
        let start_end = if event.started { "start" } else { "end" };
        let line = format!("{minute:.1} {agent} {what} {start_end} {}", event.title);
        let record = serde_json::json!({
            "minute": minute,
            "agent": agent,
            "step": what,
            "started": event.started,
            "id": event.id,
            "title": event.title,
        });
        let mut state = state.lock().expect("the event lock");
        println!("{line}");
        match state.file.as_mut() {
            Some(file) => {
                if let Err(e) = writeln!(file, "{record}") {
                    warn(&mut state, &home, &e.to_string());
                }
            }
            None => {
                let why = state.open_err.clone();
                warn(&mut state, &home, &why);
            }
        }
    }
}

/// The state of one sink: the event file and the one warning.
struct State {
    file: Option<std::fs::File>,
    /// Why the file could not be opened, for the one warning.
    open_err: String,
    warned: bool,
}

/// Opens the event file, making the home folder when it is missing.
fn open(home: &Path) -> State {
    let path = home.join("events.jsonl");
    match std::fs::create_dir_all(home).and_then(|_| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
    }) {
        Ok(file) => State {
            file: Some(file),
            open_err: String::new(),
            warned: false,
        },
        Err(e) => State {
            file: None,
            open_err: e.to_string(),
            warned: false,
        },
    }
}

/// The one warning on stderr: the first time a line cannot be written, and
/// never again. The run goes on.
fn warn(state: &mut State, home: &Path, why: &str) {
    if !state.warned {
        state.warned = true;
        eprintln!(
            "dsh-pair: cannot write {}: {why}",
            home.join("events.jsonl").display()
        );
    }
}