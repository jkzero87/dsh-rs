//! The table of states: what the two agents share instead of messages. One
//! entry per task — its agent, its files, its changes and whether it is
//! ready — and [`States::block`], the short text one agent gets: what the
//! other agent took and changed, and what of the other's is ready.

use std::collections::BTreeMap;

use crate::Agent;

/// One change of a task: the name of the item and its shape, the signature
/// of a fn or the whole item, and the files that use it.
#[derive(Debug)]
struct Change {
    name: String,
    shape: String,
    used_in: Vec<String>,
}

/// One entry of the table: one task.
#[derive(Debug)]
struct Entry {
    agent: Agent,
    files: Vec<String>,
    changes: Vec<Change>,
    ready: bool,
}

/// The table of states: one entry per task, in task order.
#[derive(Debug, Default)]
pub struct States {
    tasks: BTreeMap<usize, Entry>,
}

impl States {
    /// `agent` takes `task` with these files: the entry is new or replaced.
    pub fn take(&mut self, agent: Agent, task: usize, files: &[String]) {
        self.tasks.insert(
            task,
            Entry {
                agent,
                files: files.to_vec(),
                changes: Vec::new(),
                ready: false,
            },
        );
    }

    /// One change of `task`: with a name the task already has it replaces
    /// that change, and it goes to the end otherwise. Nothing happens when
    /// the task has no entry.
    pub fn change(&mut self, agent: Agent, task: usize, name: &str, shape: &str, used_in: &[String]) {
        let Some(entry) = self.tasks.get_mut(&task) else {
            return;
        };
        let change = Change {
            name: name.to_string(),
            shape: shape.to_string(),
            used_in: used_in.to_vec(),
        };
        match entry.changes.iter().position(|c| c.name == change.name) {
            Some(i) => entry.changes[i] = change,
            None => entry.changes.push(change),
        }
        let _ = agent;
    }

    /// `task` is ready.
    pub fn ready(&mut self, task: usize) {
        if let Some(entry) = self.tasks.get_mut(&task) {
            entry.ready = true;
        }
    }

    /// The task the other agent of `agent` has taken and is not ready: the
    /// piece it writes now. None when it has none. The lowest id first.
    pub fn writing_task(&self, agent: Agent) -> Option<usize> {
        self.tasks
            .iter()
            .find(|(_, entry)| entry.agent == agent.other() && !entry.ready)
            .map(|(id, _)| *id)
    }

    /// Takes the entry of `task` off the table.
    pub fn release(&mut self, task: usize) {
        self.tasks.remove(&task);
    }

    /// The text for `agent`, "" when there is nothing to say. One line per
    /// entry, in task order: what the other agent took that is not ready,
    /// every change of a task that is not ready, of either agent, and every
    /// change of a ready task of the other agent.
    pub fn block(&self, agent: Agent) -> String {
        self.block_lines(agent, true)
    }

    /// The block for `agent` without the TAKEN lines: they say "do not
    /// change these files", and an early write needs the files the other
    /// agent took. Every other line is as in [`States::block`].
    pub fn block_early(&self, agent: Agent) -> String {
        self.block_lines(agent, false)
    }

    fn block_lines(&self, agent: Agent, taken: bool) -> String {
        let other = agent.other();
        let mut lines: Vec<String> = Vec::new();
        for entry in self.tasks.values() {
            if taken && entry.agent == other && !entry.ready {
                lines.push(format!(
                    "{} TAKEN {}: do not change these files",
                    letter(entry.agent),
                    entry.files.join(", ")
                ));
            }
            for change in &entry.changes {
                if !entry.ready {
                    let used = if change.used_in.is_empty() {
                        String::new()
                    } else {
                        format!(", used in {}", change.used_in.join(", "))
                    };
                    lines.push(format!(
                        "{} CHANGED {}{}: {}",
                        letter(entry.agent),
                        change.name,
                        used,
                        oneline(&change.shape)
                    ));
                } else if entry.agent == other {
                    lines.push(format!(
                        "{} READY {}: {}",
                        letter(entry.agent),
                        change.name,
                        oneline(&change.shape)
                    ));
                }
            }
        }
        if lines.is_empty() {
            return String::new();
        }
        let mut out = String::from("STATES (A and B are the two agents)");
        for line in lines {
            out.push('\n');
            out.push_str(&line);
        }
        out
    }
}

/// The letter of an agent.
fn letter(agent: Agent) -> &'static str {
    match agent {
        Agent::A => "A",
        Agent::B => "B",
    }
}

/// A shape on one line: its spaces joined, cut at 300 characters.
fn oneline(shape: &str) -> String {
    shape
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_change_ready_release() {
        let mut states = States::default();
        states.take(Agent::A, 0, &["crates/x/src/a.rs".to_string()]);
        assert_eq!(
            states.block(Agent::B),
            "STATES (A and B are the two agents)\nA TAKEN crates/x/src/a.rs: do not change these files"
        );
        states.change(
            Agent::A,
            0,
            "Summary",
            "fn  summary (x: u32) -> u32",
            &["crates/x/tests/c.rs".to_string()],
        );
        states.change(Agent::A, 0, "Other", "struct Other;", &[]);
        assert_eq!(
            states.block(Agent::B),
            "STATES (A and B are the two agents)\nA TAKEN crates/x/src/a.rs: do not change these files\nA CHANGED Summary, used in crates/x/tests/c.rs: fn summary (x: u32) -> u32\nA CHANGED Other: struct Other;"
        );
        states.ready(0);
        assert_eq!(
            states.block(Agent::B),
            "STATES (A and B are the two agents)\nA READY Summary: fn summary (x: u32) -> u32\nA READY Other: struct Other;"
        );
        states.release(0);
        assert_eq!(states.block(Agent::B), "");
    }

    #[test]
    fn block_early_keeps_the_changed_and_ready_lines_without_the_taken() {
        let mut states = States::default();
        states.take(Agent::A, 0, &["crates/x/src/a.rs".to_string()]);
        states.change(
            Agent::A,
            0,
            "Summary",
            "fn  summary (x: u32) -> u32",
            &["crates/x/tests/c.rs".to_string()],
        );
        states.change(Agent::B, 0, "Other", "struct Other;", &[]);
        // Not ready: the TAKEN line goes, the CHANGED lines stay.
        assert_eq!(
            states.block_early(Agent::B),
            "STATES (A and B are the two agents)\nA CHANGED Summary, used in crates/x/tests/c.rs: fn summary (x: u32) -> u32\nA CHANGED Other: struct Other;"
        );
        states.ready(0);
        // Ready: the READY lines stay.
        assert_eq!(
            states.block_early(Agent::B),
            "STATES (A and B are the two agents)\nA READY Summary: fn summary (x: u32) -> u32\nA READY Other: struct Other;"
        );
    }
}