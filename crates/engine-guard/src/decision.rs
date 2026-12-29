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
}

impl Decision {
    pub fn new() -> Self {
        Decision {
            ram_low: 0,
            card_low: HashMap::new(),
            pending: None,
            tick: 0,
        }
    }

    pub fn decide(
        &mut self,
        _ram_mib: Option<u64>,
        _cards: &[CardSample],
        _engines: &[Engine],
        _limits: &Limits,
    ) -> Option<Action> {
        None
    }
}