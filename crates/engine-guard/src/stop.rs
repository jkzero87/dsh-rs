use crate::decision::Engine;
use crate::readers::{stat_alive, stat_start_ticks};
use std::time::{Duration, Instant};

/// Send sig to pid unless it is not signalable or its identity changed:
/// pids of 1 or less are never signalled (kill(0) and kill(-1) reach other
/// processes), and the start time re-read from stat must equal expect.
fn signal(pid: i32, expect: u64, sig: libc::c_int, root: &std::path::Path) {
    if pid <= 1 {
        return;
    }
    if stat_start_ticks(root, pid) != Some(expect) {
        return;
    }
    unsafe {
        libc::kill(pid, sig);
    }
}

/// SIGTERM watch, server, engine in that order, then poll every 50 ms for up
/// to 3 s and SIGKILL the survivors. Before every signal the start time is
/// rechecked; pids of 1 or less and zombies (state Z) are left alone.
pub fn stop_engine(eng: &Engine, root: &std::path::Path) {
    let targets = [
        (eng.pid_watch, eng.start_watch),
        (eng.pid_server, eng.start_server),
        (eng.pid_engine, eng.start_engine),
    ];
    for &(pid, expect) in &targets {
        signal(pid, expect, libc::SIGTERM, root);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let survivors;
    loop {
        let found: Vec<_> = targets
            .iter()
            .copied()
            .filter(|&(pid, _)| pid > 1)
            .filter(|&(pid, expect)| {
                stat_start_ticks(root, pid) == Some(expect) && stat_alive(root, pid)
            })
            .collect();
        if found.is_empty() || Instant::now() >= deadline {
            survivors = found;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for &(pid, expect) in &survivors {
        signal(pid, expect, libc::SIGKILL, root);
    }
}