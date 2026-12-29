//! Tests of the readers and stop of engine-guard (task 3), written from the
//! signatures and the promise text only. Every test carries the sentence it
//! checks. The fake /proc is a temp dir with numeric subfolders holding
//! comm, cmdline and stat files written by the tests themselves.

use engine_guard::decision::Engine;
use engine_guard::readers::{
    find_engines, meminfo_available_mib, parse_smi_line, stat_start_ticks, watcher_running,
};
use engine_guard::stop::stop_engine;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A fresh temp dir for one test, as a fake /proc root.
fn tmp_root(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "engine-guard-readers-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn cleanup(root: &Path) {
    let _ = std::fs::remove_dir_all(root);
}

/// Builds a stat line with pid in field 1, (comm) in field 2, state in
/// field 3, ppid in field 4, filler in fields 5..=21 and the start time in
/// field 22 (starttime), exactly as /proc/<pid>/stat lays it out.
fn stat_line(pid: i32, comm: &str, state: char, ppid: i32, start_ticks: u64) -> String {
    let mut fields: Vec<String> = vec![
        pid.to_string(),
        format!("({})", comm),
        state.to_string(),
        ppid.to_string(),
    ];
    for i in 5..=21 {
        fields.push(format!("{}", i));
    }
    fields.push(start_ticks.to_string()); // field 22: starttime
    fields.push("0".to_string());
    fields.join(" ")
}

/// Writes one fake process folder: comm, stat, and optionally cmdline
/// (NUL-separated arguments).
fn write_proc(
    root: &Path,
    pid: i32,
    comm: &str,
    state: char,
    ppid: i32,
    start_ticks: u64,
    cmdline: Option<&[&str]>,
) {
    let dir = root.join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("comm"), format!("{}\n", comm)).unwrap();
    std::fs::write(
        dir.join("stat"),
        format!("{}\n", stat_line(pid, comm, state, ppid, start_ticks)),
    )
    .unwrap();
    if let Some(args) = cmdline {
        let mut s = String::new();
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                s.push('\0');
            }
            s.push_str(a);
        }
        std::fs::write(dir.join("cmdline"), s).unwrap();
    }
}

/// Reads the real start time (field 22) of pid from the real /proc stat,
/// without using the code under test: strip the parens of comm, split the
/// rest on whitespace, ppid is the first field, starttime the nineteenth.
fn real_start_ticks(pid: i32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    let open = s.rfind('(')?;
    let close = s.rfind(')')?;
    let rest: Vec<&str> = s[close + 1..].split_whitespace().collect();
    // rest[0] is state (field 3), so starttime (field 22) is rest[19].
    rest.get(19)?.parse().ok()
}

/// Spawns a /bin/sleep 30 child (never a real engine, no GPU) and returns
/// it for stop_engine to act on.
fn spawn_sleep() -> std::process::Child {
    std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("could not spawn /bin/sleep 30")
}

/// meminfo_available_mib reads a written meminfo and converts kB to MiB:
/// "MemAvailable: 4194304 kB" -> Some(4096); a missing file or a missing
/// MemAvailable line gives None.
#[test]
fn meminfo_reads_written_value_and_none_when_missing() {
    let root = tmp_root("meminfo");
    std::fs::write(
        root.join("meminfo"),
        "MemTotal:       16384000 kB\nMemFree:         1000 kB\nMemAvailable:    4194304 kB\nSwapTotal:            0 kB\n",
    )
    .unwrap();
    assert_eq!(
        meminfo_available_mib(&root),
        Some(4096),
        "4194304 kB must read as 4096 MiB"
    );
    // The line is missing: None.
    std::fs::write(root.join("meminfo"), "MemTotal:       16384000 kB\n").unwrap();
    assert_eq!(meminfo_available_mib(&root), None, "missing line must give None");
    // The file is missing: None.
    std::fs::remove_file(root.join("meminfo")).unwrap();
    assert_eq!(meminfo_available_mib(&root), None, "missing file must give None");
    cleanup(&root);
}

/// stat_start_ticks reads a written stat: field 22 (the start time) of
/// root/<pid>/stat; an unreadable stat gives None.
#[test]
fn stat_start_ticks_reads_written_stat_and_none_when_unreadable() {
    let root = tmp_root("stat");
    write_proc(&root, 4242, "sleep", 'S', 1, 987654, None);
    assert_eq!(
        stat_start_ticks(&root, 4242),
        Some(987654),
        "field 22 must be read as the start time"
    );
    // No such pid folder: unreadable, None.
    assert_eq!(stat_start_ticks(&root, 999999), None, "missing stat must give None");
    // Garbage stat: unreadable, None.
    std::fs::create_dir_all(root.join("7777")).unwrap();
    std::fs::write(root.join("7777").join("stat"), "garbage\n").unwrap();
    assert_eq!(stat_start_ticks(&root, 7777), None, "garbage stat must give None");
    cleanup(&root);
}

/// parse_smi_line parses "index, free, Enabled|Disabled": "0, 1234,
/// Enabled" -> Some{index:0, free_mib:1234, display:true}, "1, 56,
/// Disabled" -> Some{index:1, free_mib:56, display:false}; "junk" -> None.
#[test]
fn parse_smi_line_parses_enabled_disabled_and_junk() {
    let a = parse_smi_line("0, 1234, Enabled").expect("valid line must parse");
    assert_eq!(
        (a.index, a.free_mib, a.display),
        (0, 1234, true),
        "Enabled line must parse"
    );
    let b = parse_smi_line("1, 56, Disabled").expect("valid line must parse");
    assert_eq!(
        (b.index, b.free_mib, b.display),
        (1, 56, false),
        "Disabled line must parse with display false"
    );
    assert!(
        parse_smi_line("junk").is_none(),
        "an unreadable line must give None"
    );
}

/// find_engines finds engines in /proc: a chain basalt-e5 -> parent
/// engine-server -> grandparent bash running tools/engine_watch.sh, and
/// parses the --gpu argument ("0" -> [0], "0,1" -> [0,1]) into gpus.
#[test]
fn find_engines_finds_chain_and_parses_gpus() {
    let root = tmp_root("find");
    // Engine 1: basalt-e5 (100) -> engine-server (200) -> bash (300).
    write_proc(
        &root,
        100,
        "basalt-e5",
        'S',
        200,
        11,
        Some(&["basalt-e5", "--gpu", "0"]),
    );
    write_proc(&root, 200, "engine-server", 'S', 300, 22, None);
    write_proc(
        &root,
        300,
        "bash",
        'S',
        1,
        33,
        Some(&["bash", "tools/engine_watch.sh"]),
    );
    // Engine 2 with two gpus: basalt-e5 (400) -> engine-server (500) -> bash (600).
    write_proc(
        &root,
        400,
        "basalt-e5",
        'S',
        500,
        44,
        Some(&["basalt-e5", "--gpu", "0,1"]),
    );
    write_proc(&root, 500, "engine-server", 'S', 600, 55, None);
    write_proc(
        &root,
        600,
        "bash",
        'S',
        1,
        66,
        Some(&["/bin/bash", "engine_watch.sh"]),
    );
    let engines = find_engines(&root);
    assert_eq!(engines.len(), 2, "both intact chains must be found");
    let e1 = engines
        .iter()
        .find(|e| e.pid_engine == 100)
        .expect("engine 100 must be found");
    assert_eq!(
        (e1.pid_watch, e1.pid_server),
        (300, 200),
        "watch is the grandparent bash, server the parent"
    );
    assert_eq!(e1.gpus, vec![0], "--gpu 0 must parse to [0]");
    assert_eq!(
        (e1.start_watch, e1.start_server, e1.start_engine),
        (33, 22, 11),
        "start times come from the three stat files"
    );
    let e2 = engines
        .iter()
        .find(|e| e.pid_engine == 400)
        .expect("engine 400 must be found");
    assert_eq!(e2.gpus, vec![0, 1], "--gpu 0,1 must parse to [0,1]");
    cleanup(&root);
}

/// find_engines skips a broken chain (wrong comm, missing grandparent, no
/// --gpu) and an engine whose start time cannot be read.
#[test]
fn find_engines_skips_broken_chains_and_unreadable_start() {
    let root = tmp_root("broken");
    // Wrong comm: the engine process is not basalt-e5.
    write_proc(
        &root,
        100,
        "wrongname",
        'S',
        200,
        11,
        Some(&["wrongname", "--gpu", "0"]),
    );
    write_proc(&root, 200, "engine-server", 'S', 300, 22, None);
    write_proc(
        &root,
        300,
        "bash",
        'S',
        1,
        33,
        Some(&["bash", "engine_watch.sh"]),
    );
    // Missing grandparent: engine-server's ppid folder does not exist.
    write_proc(
        &root,
        400,
        "basalt-e5",
        'S',
        500,
        11,
        Some(&["basalt-e5", "--gpu", "0"]),
    );
    write_proc(&root, 500, "engine-server", 'S', 600, 22, None);
    // No --gpu in the engine cmdline.
    write_proc(&root, 700, "basalt-e5", 'S', 800, 11, Some(&["basalt-e5"]));
    write_proc(&root, 800, "engine-server", 'S', 900, 22, None);
    write_proc(
        &root,
        900,
        "bash",
        'S',
        1,
        33,
        Some(&["bash", "engine_watch.sh"]),
    );
    // Start time cannot be read: intact chain but the engine's stat is garbage.
    write_proc(
        &root,
        1000,
        "basalt-e5",
        'S',
        1100,
        11,
        Some(&["basalt-e5", "--gpu", "0"]),
    );
    write_proc(&root, 1100, "engine-server", 'S', 1200, 22, None);
    write_proc(
        &root,
        1200,
        "bash",
        'S',
        1,
        33,
        Some(&["bash", "engine_watch.sh"]),
    );
    std::fs::write(root.join("1000").join("stat"), "garbage\n").unwrap();
    assert!(
        find_engines(&root).is_empty(),
        "no broken chain and no unreadable-start engine may be returned"
    );
    cleanup(&root);
}

/// watcher_running is true when any process has comm bash and
/// engine_watch.sh in its cmdline, with or without an engine under it; it
/// is false with no watcher.
#[test]
fn watcher_running_true_without_engine_and_false_without_watcher() {
    // A watcher with no engine under it still counts: true.
    let root = tmp_root("watcher");
    write_proc(
        &root,
        300,
        "bash",
        'S',
        1,
        33,
        Some(&["bash", "tools/engine_watch.sh"]),
    );
    assert!(
        watcher_running(&root),
        "a watcher with no engine under it must still be running"
    );
    cleanup(&root);
    // No watcher at all: false.
    let root = tmp_root("nowatcher");
    std::fs::create_dir_all(root.join("100")).unwrap();
    std::fs::write(root.join("100").join("comm"), "sleep\n").unwrap();
    assert!(!watcher_running(&root), "no watcher must give false");
    cleanup(&root);
}

/// With a fake root whose stat files carry a start time different from the
/// child's real one, stop_engine sends nothing and the child is still alive
/// afterwards (kill it yourself).
#[test]
fn stop_engine_sends_nothing_when_start_time_differs() {
    let mut child = spawn_sleep();
    let pid = child.id() as i32;
    let root = tmp_root("mismatch");
    // The engine carries the child's real start time; the fake root carries
    // the child's pid but a different start time (real start ticks are read
    // from the real /proc).
    let real = real_start_ticks(pid).expect("the child's real start time must be readable");
    write_proc(&root, pid, "sleep", 'S', 1, real + 1, None);
    let eng = Engine {
        pid_watch: pid,
        pid_server: pid,
        pid_engine: pid,
        gpus: vec![],
        start_watch: real,
        start_server: real,
        start_engine: real,
    };
    stop_engine(&eng, &root);
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "with a differing start time nothing must be sent: the child must be alive"
    );
    child.kill().unwrap();
    let _ = child.wait();
    cleanup(&root);
}

/// With a fake root carrying the child's real start time, stop_engine
/// SIGTERMs it and it dies within 3 s.
#[test]
fn stop_engine_sigterms_when_start_time_matches() {
    let mut child = spawn_sleep();
    let pid = child.id() as i32;
    let root = tmp_root("match");
    let real = real_start_ticks(pid).expect("the child's real start time must be readable");
    write_proc(&root, pid, "sleep", 'S', 1, real, None);
    let eng = Engine {
        pid_watch: pid,
        pid_server: pid,
        pid_engine: pid,
        gpus: vec![],
        start_watch: real,
        start_server: real,
        start_engine: real,
    };
    let start = Instant::now();
    stop_engine(&eng, &root);
    // The child must be dead within 3 s of the call.
    let deadline = start + Duration::from_secs(3);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the child must die within 3 s of stop_engine"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    cleanup(&root);
}

/// stop_engine never signals a pid of 1 or less: with pids 0 and -1, whose
/// fake stat files carry the matching start time, it sends nothing; a child
/// sleep started by the test is still alive.
#[test]
fn stop_engine_never_signals_pid_zero_or_minus_one() {
    let mut witness = spawn_sleep();
    let root = tmp_root("zero-neg");
    // Fake stat files for pid 0 and pid -1 with the matching start time, so
    // the start-time recheck alone would pass; only the pid guard can stop
    // the signals.
    write_proc(&root, 0, "sleep", 'S', 1, 4242, None);
    write_proc(&root, -1, "sleep", 'S', 1, 4343, None);
    let eng = Engine {
        pid_watch: 0,
        pid_server: -1,
        pid_engine: 0,
        gpus: vec![],
        start_watch: 4242,
        start_server: 4343,
        start_engine: 4242,
    };
    stop_engine(&eng, &root);
    assert!(
        witness.try_wait().expect("try_wait").is_none(),
        "kill(0) and kill(-1) reach other processes: the witness child must be alive"
    );
    witness.kill().unwrap();
    let _ = witness.wait();
    cleanup(&root);
}