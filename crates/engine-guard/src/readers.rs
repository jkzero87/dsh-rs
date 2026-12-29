#![allow(unused_variables)]

use crate::decision::{CardSample, Engine};

pub fn meminfo_available_mib(_root: &std::path::Path) -> Option<u64> {
    None
}

pub fn stat_start_ticks(_root: &std::path::Path, _pid: i32) -> Option<u64> {
    None
}

pub fn find_engines(_root: &std::path::Path) -> Vec<Engine> {
    Vec::new()
}

pub fn watcher_running(_root: &std::path::Path) -> bool {
    false
}

pub fn parse_smi_line(_line: &str) -> Option<CardSample> {
    None
}

pub fn write_oom_score_adj(_pid: i32, _value: i32) -> std::io::Result<()> {
    Ok(())
}