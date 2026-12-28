//! The drawer: conversations parked in RAM, for when another one takes the card's place.
//!
//! A conversation parks when a run's input does not continue it: the drawer holds its live tokens, its snapshots,
//! the running state at live.len(), the id of its cells in the engine's RAM and the bytes the save takes. The
//! budget comes from E5_PARK_MIB - missing means `DEFAULT_PARK_MIB`, and 0 turns parking off, and then no engine
//! call is ever made for it. When the budget is short, the one parked longest ago leaves first (the rule Basalt's
//! conversation cache runs, conversation_cache.hpp make_room); one larger than the whole budget never parks.
//!
//! The rules here are pure - no engine call - so they are tested without one; the calls live in serve.rs.

use crate::conversation::{resume_at, Snapshot};

/// The least tokens a conversation may hold and still park: below it the conversation leaves with the card.
pub const MIN_PARK_TOKENS: usize = 2048;

/// The budget in MiB when E5_PARK_MIB is missing or does not parse.
pub const DEFAULT_PARK_MIB: usize = 4096;

/// The budget in MiB: E5_PARK_MIB, missing or unparseable means `DEFAULT_PARK_MIB`. 0 turns parking off.
pub fn park_budget_mib() -> usize {
    match std::env::var("E5_PARK_MIB") {
        Err(_) => DEFAULT_PARK_MIB,
        Ok(raw) => raw.trim().parse().unwrap_or(DEFAULT_PARK_MIB),
    }
}

/// The bring-back rule, the one the drawer and PMATCH share: a parked conversation comes back only for a point
/// later than the current one gives and at least half of its own live length. Every chat starts with the same
/// instructions, so a point at the beginning alone must never bring a long chat back and lose its body.
pub fn brings_back(cur: usize, point: usize, live_len: usize) -> bool {
    point > cur && point * 2 >= live_len
}

/// One parked conversation: its live tokens, its snapshots, the running state at live.len(), the id of its cells
/// in the engine's RAM, the bytes the save takes in all and the drawer's tick when it left the card (the
/// longest-ago tick leaves first).
pub struct Parked {
    pub live: Vec<i32>,
    pub snapshots: Vec<Snapshot>,
    pub state: Vec<u8>,
    pub cells_id: i64,
    pub bytes: usize,
    pub tick: u64,
}

/// What `Drawer::admit` answers: the entry is in, with the ones evicted to make room, or it never parks.
pub enum Admitted {
    /// The entry is in; the ones the drawer let leave to make room, oldest first.
    In { evicted: Vec<Parked> },
    /// The entry is larger than the whole budget: it never parks.
    TooBig,
}

/// The drawer: the parked conversations in the order they parked, the budget in bytes and the park's tick.
pub struct Drawer {
    entries: Vec<Parked>,
    budget: usize,
    tick: u64,
}

impl Drawer {
    /// An empty drawer under a budget of `budget_mib` MiB. 0 MiB turns parking off.
    pub fn new(budget_mib: usize) -> Self {
        Drawer {
            entries: Vec::new(),
            budget: budget_mib.saturating_mul(1 << 20),
            tick: 0,
        }
    }

    /// The budget in bytes.
    pub fn budget_bytes(&self) -> usize {
        self.budget
    }

    /// The bytes the entries hold.
    pub fn total_bytes(&self) -> usize {
        self.entries.iter().map(|entry| entry.bytes).sum()
    }

    /// The entries, oldest first.
    pub fn entries(&self) -> &[Parked] {
        &self.entries
    }

    /// Puts `entry` in: while the drawer passes the budget, the one parked longest ago leaves first; an entry
    /// larger than the whole budget never parks.
    pub fn admit(&mut self, mut entry: Parked) -> Admitted {
        if entry.bytes > self.budget {
            return Admitted::TooBig;
        }
        self.tick += 1;
        entry.tick = self.tick;
        self.entries.push(entry);
        let mut evicted = Vec::new();
        while self.total_bytes() > self.budget {
            // The entries keep the order they parked in: the first is the one parked longest ago.
            match self.entries.first_mut() {
                None => break,
                Some(_) => evicted.push(self.entries.remove(0)),
            }
        }
        Admitted::In { evicted }
    }

    /// The best resume point among the entries that `brings_back` admits: the largest `resume_at` they give with
    /// the entry's place. None when no entry admits, the drawer empty included. `cur` is the point the current
    /// conversation gives for the same input.
    pub fn best_resume(&self, input: &[i32], cur: usize) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for (at, entry) in self.entries.iter().enumerate() {
            let point = resume_at(&entry.live, &entry.snapshots, input);
            if !brings_back(cur, point, entry.live.len()) {
                continue;
            }
            match best {
                Some((now, _)) if now >= point => {}
                _ => best = Some((point, at)),
            }
        }
        best
    }

    /// Takes the entry at `at` out: it comes back, it leaves the drawer.
    pub fn take(&mut self, at: usize) -> Parked {
        self.entries.remove(at)
    }

    /// Every entry whose live is a prefix of `live`: the conversation now live has read past it, it leaves. The
    /// entries go out oldest first.
    pub fn drop_prefixes(&mut self, live: &[i32]) -> Vec<Parked> {
        let hit: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| live.starts_with(&entry.live))
            .map(|(at, _)| at)
            .collect();
        let mut gone = Vec::new();
        for at in hit.into_iter().rev() {
            gone.push(self.entries.remove(at));
        }
        gone
    }
}