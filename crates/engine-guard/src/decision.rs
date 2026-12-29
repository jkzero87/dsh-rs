#![allow(unused_variables)]

use std::collections::HashMap;

pub struct Limits {
    pub ram_mib: u64,
    pub card_mib: u64,
}

pub struct Engine {
    pub pid_watch: i32,
    pub pid_server: i32,
    pub pid_engine: i32,
    pub gpus: Vec<u32>,
    pub start_watch: u64,
    pub start_server: u64,
    pub start_engine: u64,
}

pub struct CardSample {
    pub index: u32,
    pub free_mib: u64,
    pub display: bool,
}

pub struct Pending {
    pub pid_engine: i32,
    pub due_tick: u64,
}

pub enum Action {
    StopRam { pid_engine: i32, second: bool },
    StopCard { pid_engine: i32, card: u32 },
}

pub struct Decision {
    pub ram_low: u32,
    pub card_low: HashMap<u32, u32>,
    pub pending: Option<Pending>,
    pub tick: u64,
    /// Last display state seen for each card. The loop and nvidia-smi are
    /// not in step, so a tick can carry no samples; the stop order must
    /// still know which cards drew a monitor.
    last_display: HashMap<u32, bool>,
}

impl Decision {
    pub fn new() -> Self {
        Decision {
            ram_low: 0,
            card_low: HashMap::new(),
            pending: None,
            tick: 0,
            last_display: HashMap::new(),
        }
    }

    pub fn decide(
        &mut self,
        ram_mib: Option<u64>,
        cards: &[CardSample],
        engines: &[Engine],
        limits: &Limits,
    ) -> Option<Action> {
        // tick counts every call, including calls with a None ram_mib.
        self.tick += 1;

        // A pending whose engine is no longer in the list is dropped at once.
        if let Some(p) = &self.pending {
            if !engines.iter().any(|e| e.pid_engine == p.pid_engine) {
                self.pending = None;
            }
        }

        // RAM counter: strictly below the limit raises it, at-or-above resets
        // it to 0; a None reading leaves it untouched.
        if let Some(ram) = ram_mib {
            if ram < limits.ram_mib {
                self.ram_low = self.ram_low.saturating_add(1);
            } else {
                self.ram_low = 0;
            }
        }

        // Remember the display state of every card seen in this tick; a
        // tick with no samples for a card leaves its last state alone.
        for sample in cards {
            self.last_display.insert(sample.index, sample.display);
        }

        // Card counters: only display cards are counted. A card with no
        // sample in this tick leaves its counter untouched; a display card
        // below the limit raises its counter, at-or-above resets it to 0;
        // a sample with display false resets the counter of that card to
        // 0, so a stale count cannot stop an engine that appears on it
        // later.
        for sample in cards {
            if !sample.display {
                self.card_low.insert(sample.index, 0);
                continue;
            }
            let counter = self.card_low.entry(sample.index).or_insert(0);
            if sample.free_mib < limits.card_mib {
                *counter = counter.saturating_add(1);
            } else {
                *counter = 0;
            }
        }

        // A card stop outranks a RAM stop within one tick.
        if let Some((card, pid_engine)) = pick_card_stop(&self.card_low, engines) {
            self.card_low.insert(card, 0);
            return Some(Action::StopCard { pid_engine, card });
        }

        // While pending is set there is no RAM stop before due_tick; at
        // due_tick the second engine is stopped if it is still there and RAM
        // is again >= 2, otherwise pending is dropped. Either way the normal
        // rule applies again from the next tick on.
        if let Some(p) = &self.pending {
            let pid = p.pid_engine;
            let due = p.due_tick;
            if self.tick >= due {
                self.pending = None;
                if engines.iter().any(|e| e.pid_engine == pid) && self.ram_low >= 2 {
                    return Some(Action::StopRam {
                        pid_engine: pid,
                        second: true,
                    });
                }
            }
            return None;
        }

        // Normal RAM rule: at ram_low >= 2 stop the first engine; with more
        // than one engine the other goes pending at tick + 5.
        if self.ram_low >= 2 && !engines.is_empty() {
            let ordered = order_engines(&self.last_display, engines);
            if ordered.len() >= 2 {
                self.pending = Some(Pending {
                    pid_engine: ordered[1].pid_engine,
                    due_tick: self.tick + 5,
                });
            }
            return Some(Action::StopRam {
                pid_engine: ordered[0].pid_engine,
                second: false,
            });
        }

        None
    }
}

/// True if the card with this index drew a monitor the last time it was
/// seen; a card never seen counts as no monitor.
fn display_of(last_display: &HashMap<u32, bool>, index: u32) -> bool {
    last_display.get(&index).copied().unwrap_or(false)
}

fn first_gpu(engine: &Engine) -> u32 {
    engine.gpus.first().copied().unwrap_or(u32::MAX)
}

/// Engines in stop order: the one with no display (monitor) cards first,
/// then fewest display cards, ties by smaller gpus[0] then smaller
/// pid_engine. The display state of each card is the last one seen for
/// that card, not only the samples of this tick.
fn order_engines<'a>(last_display: &HashMap<u32, bool>, engines: &'a [Engine]) -> Vec<&'a Engine> {
    let mut ordered: Vec<&Engine> = engines.iter().collect();
    ordered.sort_by(|a, b| {
        let a_has_display = a
            .gpus
            .iter()
            .any(|g| display_of(last_display, *g));
        let b_has_display = b
            .gpus
            .iter()
            .any(|g| display_of(last_display, *g));
        a_has_display
            .cmp(&b_has_display)
            .then_with(|| {
                let a_count = a
                    .gpus
                    .iter()
                    .filter(|g| display_of(last_display, **g))
                    .count();
                let b_count = b
                    .gpus
                    .iter()
                    .filter(|g| display_of(last_display, **g))
                    .count();
                a_count.cmp(&b_count)
            })
            .then_with(|| first_gpu(a).cmp(&first_gpu(b)))
            .then_with(|| a.pid_engine.cmp(&b.pid_engine))
    });
    ordered
}

/// The lowest card index whose counter is >= 2 and that some engine uses;
/// None when no such card exists (e.g. no engine uses it).
fn pick_card_stop(card_low: &HashMap<u32, u32>, engines: &[Engine]) -> Option<(u32, i32)> {
    let mut best: Option<(u32, i32)> = None;
    for (&card, &count) in card_low {
        if count < 2 {
            continue;
        }
        let mut pid: Option<i32> = None;
        for engine in engines {
            if engine.gpus.contains(&card) {
                pid = Some(match pid {
                    Some(p) if p <= engine.pid_engine => p,
                    _ => engine.pid_engine,
                });
            }
        }
        if let Some(pid) = pid {
            match best {
                Some((c, _)) if c <= card => {}
                _ => best = Some((card, pid)),
            }
        }
    }
    best
}