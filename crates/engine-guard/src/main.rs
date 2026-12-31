use engine_guard::decision::{Action, CardSample, Decision, Engine, Limits};
use engine_guard::readers::{
    find_engines, meminfo_available_mib, parse_smi_line, watcher_running, write_oom_score_adj,
};
use engine_guard::stop::stop_engine;
use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Events the nvidia-smi reader thread sends to the main loop.
enum SmiEvent {
    /// One parsed card sample.
    Sample(CardSample),
    /// The stream went down (process exit, spawn failure, one unreadable
    /// line or five seconds without a line): the RAM limit keeps working
    /// and nvidia-smi is restarted five seconds later.
    Down,
}

/// Whether the main loop has card samples from the reader: never saw any,
/// sees them now, or is blind (the stream went down after the first line,
/// or no sample came in the first 10 s).
enum StreamState {
    NoSamples,
    Up,
    Blind,
}

/// The home directory, from $HOME.
fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// One line "YYYY-MM-DD HH:MM:SS" from gettimeofday plus localtime, the
/// house style of the date engine_watch.sh prints.
fn now_str() -> String {
    let tv = unsafe {
        let mut tv = std::mem::zeroed::<libc::timeval>();
        libc::gettimeofday(&mut tv, std::ptr::null_mut());
        tv
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&tv.tv_sec, &mut tm);
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

/// One error naming the variable and the value, then exit 1.
fn bad_limit(name: &str, value: &str) -> ! {
    eprintln!("engine-guard: {} must be a number, got {}", name, value);
    std::process::exit(1);
}

/// GUARD_RAM_MIB (default 3072) and GUARD_CARD_MIB (default 300); a value
/// that is not a number prints one error to stderr and exits 1.
fn limits_from_env() -> Limits {
    let ram = match std::env::var("GUARD_RAM_MIB") {
        Ok(v) => match v.trim().parse::<u64>() {
            Ok(n) => n,
            Err(_) => bad_limit("GUARD_RAM_MIB", &v),
        },
        Err(_) => 3072,
    };
    let card = match std::env::var("GUARD_CARD_MIB") {
        Ok(v) => match v.trim().parse::<u64>() {
            Ok(n) => n,
            Err(_) => bad_limit("GUARD_CARD_MIB", &v),
        },
        Err(_) => 300,
    };
    Limits {
        ram_mib: ram,
        card_mib: card,
    }
}

/// mkdir -p ~/.local/state/llmstack, open guard.lock there and flock it
/// LOCK_EX|LOCK_NB. Held: print one line and exit 0. The file is kept for
/// the whole run (main holds it until the process ends).
fn take_lock() -> std::fs::File {
    let dir = home_dir().join(".local/state/llmstack");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("guard.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap_or_else(|_| {
            eprintln!("engine-guard: cannot open {}", path.display());
            std::process::exit(1);
        });
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if locked != 0 {
        println!("engine-guard: already running");
        std::process::exit(0);
    }
    file
}

/// The card samples of the tick: everything the reader thread sent since
/// the last collection, and whether a Down event came in with them (Down
/// events only matter to the supervisor thread and to the state lines).
fn collect_samples(rx: &Receiver<SmiEvent>) -> (Vec<CardSample>, bool) {
    let mut out = Vec::new();
    let mut saw_down = false;
    while let Ok(event) = rx.try_recv() {
        match event {
            SmiEvent::Sample(sample) => out.push(sample),
            SmiEvent::Down => saw_down = true,
        }
    }
    (out, saw_down)
}

/// Spawn nvidia-smi once; the caller owns the child and its pipe.
fn spawn_smi() -> std::io::Result<Child> {
    Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,memory.free,display_active",
            "--format=csv,noheader,nounits",
            "-l",
            "1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Read the pipe until the stream goes down: EOF (the process exited), one
/// unreadable line, a read error, or five seconds without a line. The
/// caller kills the child and restarts it five seconds after the down.
fn read_smi_loop(child: &mut Child, tx: &Sender<SmiEvent>) {
    let Some(stdout) = child.stdout.take() else {
        let _ = tx.send(SmiEvent::Down);
        return;
    };
    let fd = stdout.as_raw_fd();
    let mut stream = stdout;
    let mut buf: Vec<u8> = Vec::new();
    let mut last_line = Instant::now();
    loop {
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, 500) };
        if ready < 0 {
            break;
        }
        if ready == 0 {
            // No data: five seconds without a line marks the stream down.
            if last_line.elapsed() >= Duration::from_secs(5) {
                break;
            }
            continue;
        }
        let mut tmp = [0u8; 4096];
        match stream.read(&mut tmp) {
            Ok(0) => break, // EOF: the process exited.
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                last_line = Instant::now();
                let mut down = false;
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line = String::from_utf8_lossy(&buf[..pos]).trim_end().to_string();
                    buf.drain(..=pos);
                    match parse_smi_line(&line) {
                        Some(sample) => {
                            if tx.send(SmiEvent::Sample(sample)).is_err() {
                                return; // main is gone.
                            }
                        }
                        None => {
                            // One unreadable line marks the stream down.
                            down = true;
                            break;
                        }
                    }
                }
                if down {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let _ = tx.send(SmiEvent::Down);
}

/// The nvidia-smi side: spawn once, read the pipe, send samples and Down
/// events; five seconds after the stream went down (kill the old child
/// first) start it again. A spawn failure also marks the stream down.
fn smi_supervisor(tx: Sender<SmiEvent>) {
    loop {
        let mut child = match spawn_smi() {
            Ok(child) => child,
            Err(_) => {
                let _ = tx.send(SmiEvent::Down);
                thread::sleep(Duration::from_secs(5));
                continue;
            }
        };
        read_smi_loop(&mut child, &tx);
        let _ = child.kill();
        let _ = child.wait();
        thread::sleep(Duration::from_secs(5));
    }
}

/// A copy of an engine (Engine has no Clone).
fn engine_copy(e: &Engine) -> Engine {
    Engine {
        pid_watch: e.pid_watch,
        pid_server: e.pid_server,
        pid_engine: e.pid_engine,
        gpus: e.gpus.clone(),
        start_watch: e.start_watch,
        start_server: e.start_server,
        start_engine: e.start_engine,
    }
}

/// Write 1000 to the three pids of every engine; failures are ignored (the
/// process may be gone by the time the write runs).
fn set_oom_score_adj(engines: &[Engine]) {
    for eng in engines {
        for pid in [eng.pid_watch, eng.pid_server, eng.pid_engine] {
            let _ = write_oom_score_adj(pid, 1000);
        }
    }
}

/// Append one line to ~/logs/guard.log.
fn append_log(log: &std::path::Path, line: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        let _ = writeln!(file, "{}", line);
    }
}

/// One log line from the text of `nvidia-smi pmon -c 1 -s m`: every card of
/// the output, its processes the largest first, at most 8 per card. Lines
/// that start with "#" and rows with "-" as memory are skipped.
fn users_line(text: &str) -> String {
    let mut cards: Vec<(u32, Vec<(u64, String)>)> = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // gpu pid type sm mem enc dec command: at least 8 fields; the mem
        // field ("-" when unknown) must be a number.
        if fields.len() < 8 || line.trim_start().starts_with('#') {
            continue;
        }
        let (Ok(gpu), Ok(mem)) = (fields[0].parse::<u32>(), fields[4].parse::<u64>()) else {
            continue;
        };
        let name = fields[7..].join(" ");
        match cards.iter_mut().find(|(index, _)| *index == gpu) {
            Some((_, procs)) => procs.push((mem, name)),
            None => cards.push((gpu, vec![(mem, name)])),
        }
    }
    if cards.is_empty() {
        return format!("{} users: none", now_str());
    }
    let parts: Vec<String> = cards
        .iter_mut()
        .map(|(gpu, procs)| {
            procs.sort_by(|a, b| b.0.cmp(&a.0));
            procs.truncate(8);
            let list: Vec<String> = procs
                .iter()
                .map(|(mem, name)| format!("{} {} MiB", name, mem))
                .collect();
            format!("card {}: {}", gpu, list.join(", "))
        })
        .collect();
    format!("{} users: {}", now_str(), parts.join(", "))
}

/// The one line written when the first samples of a run arrive: every
/// card, its free MiB and whether it draws a monitor.
fn cards_first_line(cards: &[CardSample]) -> String {
    let mut seen: BTreeMap<u32, &CardSample> = BTreeMap::new();
    for sample in cards {
        seen.insert(sample.index, sample);
    }
    let parts: Vec<String> = seen
        .iter()
        .map(|(index, s)| {
            format!(
                "card {}: {} MiB {}",
                index,
                s.free_mib,
                if s.display { "display" } else { "no display" }
            )
        })
        .collect();
    format!("{} cards: {}", now_str(), parts.join(", "))
}

/// One notify-send per stop; its failure is ignored. The command runs in
/// its own thread: notify-send can hang when the desktop is stuck, and
/// the loop must never wait for it.
fn notify(body: &str) {
    let body = body.to_string();
    thread::spawn(move || {
        let _ = Command::new("notify-send")
            .args(["engine-guard", body.as_str()])
            .status();
    });
}

/// The port of "--listen HOST:PORT" in a command line given as
/// NUL-separated tokens, or None when the flag, the host:port part or the
/// port number is missing.
fn listen_port(cmdline: &str) -> Option<u32> {
    let tokens: Vec<&str> = cmdline.split('\0').collect();
    for (i, token) in tokens.iter().enumerate() {
        if *token == "--listen" {
            let arg = tokens.get(i + 1)?;
            let (_, port) = arg.rsplit_once(':')?;
            return port.parse::<u32>().ok();
        }
    }
    None
}

/// The GPU argument of tools/engine_return.sh: "both" when the engine
/// uses two cards, the number of the one card otherwise.
fn gpu_arg(gpus: &[u32]) -> String {
    if gpus.len() == 1 {
        gpus[0].to_string()
    } else {
        "both".to_string()
    }
}

/// <repo>/tools/engine_return.sh from the path of the guard's own binary:
/// <repo>/target/release/engine-guard gives <repo>/tools/engine_return.sh.
/// The binary sits under <repo>/target/release, so the repo root is three
/// parents up from the binary path.
fn return_script_from(exe: &Path) -> Option<PathBuf> {
    let repo = exe.parent()?.parent()?.parent()?;
    Some(repo.join("tools").join("engine_return.sh"))
}

fn return_script() -> Option<PathBuf> {
    return_script_from(&std::env::current_exe().ok()?)
}

fn main() {
    let limits = limits_from_env();
    let _lock = take_lock();

    let root = PathBuf::from("/proc");
    let logs = home_dir().join("logs");
    let _ = std::fs::create_dir_all(&logs);
    let log = logs.join("guard.log");

    // The nvidia-smi reader: one thread feeds the channel; the supervisor
    // restarts the process five seconds after it went down.
    let (tx, rx) = channel::<SmiEvent>();
    thread::spawn(move || smi_supervisor(tx));

    let start = Instant::now();
    let mut decision = Decision::new();
    let mut engines: Vec<Engine> = Vec::new();
    let mut engines_ever = false;
    let mut stream_state = StreamState::NoSamples;
    let stopping: Arc<Mutex<HashSet<i32>>> = Arc::new(Mutex::new(HashSet::new()));
    // The lowest RAM and the lowest free memory of each card, for the one
    // summary line written at the end.
    let mut min_ram: Option<u64> = None;
    let mut min_free: BTreeMap<u32, u64> = BTreeMap::new();
    let mut tick = 0u64;

    loop {
        // Every 5 s (and at start) re-find the engines, guard their pids and
        // check whether the guard can leave.
        if tick % 5 == 0 {
            let found = find_engines(&root);
            if !found.is_empty() {
                engines_ever = true;
            }
            set_oom_score_adj(&found);
            engines = found;
            if engines.is_empty()
                && (start.elapsed() >= Duration::from_secs(30) || engines_ever)
                && !watcher_running(&root)
            {
                // No engine and no engine_watch.sh: the watcher may be
                // about to start the engine again, so leave only when both
                // are gone.
                break;
            }
        }

        // Collect the card samples of the tick and decide. The engines
        // being stopped are left out of the list given to decide.
        let (cards, saw_down) = collect_samples(&rx);
        for sample in &cards {
            let entry = min_free.entry(sample.index).or_insert(u64::MAX);
            if sample.free_mib < *entry {
                *entry = sample.free_mib;
            }
        }
        // Stream health in guard.log: one line per change of state, never
        // one per second or per failed retry. A Down before the first
        // sample is silent: the 10 s rule is what says the guard is blind.
        match stream_state {
            StreamState::NoSamples => {
                if !cards.is_empty() {
                    append_log(&log, &cards_first_line(&cards));
                    if saw_down {
                        // The stream went down in the same tick as the
                        // first samples: say the cards, say the down, and
                        // end blind.
                        append_log(&log, &format!("{} cards: stream down", now_str()));
                        stream_state = StreamState::Blind;
                    } else {
                        stream_state = StreamState::Up;
                    }
                } else if start.elapsed() >= Duration::from_secs(10) {
                    append_log(
                        &log,
                        &format!("{} cards: no sample in first 10 s", now_str()),
                    );
                    stream_state = StreamState::Blind;
                }
            }
            StreamState::Up => {
                if saw_down {
                    append_log(&log, &format!("{} cards: stream down", now_str()));
                    stream_state = StreamState::Blind;
                }
            }
            StreamState::Blind => {
                // Samples back only when the stream is really up again: a
                // Down in the same tick as samples keeps the guard blind
                // and writes nothing, so a stream that keeps failing does
                // not fill the log.
                if !cards.is_empty() && !saw_down {
                    append_log(&log, &format!("{} cards: samples back", now_str()));
                    stream_state = StreamState::Up;
                }
            }
        }
        let ram_mib = meminfo_available_mib(&root);
        if let Some(ram) = ram_mib {
            if min_ram.map_or(true, |m| ram < m) {
                min_ram = Some(ram);
            }
        }
        let stopping_guard = stopping.lock().unwrap();
        let available: Vec<Engine> = engines
            .iter()
            .filter(|eng| !stopping_guard.contains(&eng.pid_engine))
            .map(engine_copy)
            .collect();
        drop(stopping_guard);
        if let Some(action) = decision.decide(ram_mib, &cards, &available, &limits) {
            // Before acting, re-run find_engines and stop the matching
            // engine. stop_engine takes up to 3 s, so it runs in its own
            // thread and the loop keeps one tick per second.
            let pid_engine = match &action {
                Action::StopRam { pid_engine, .. } => *pid_engine,
                Action::StopCard { pid_engine, .. } => *pid_engine,
            };
            let fresh = find_engines(&root);
            // The fresh list is the current list from now on: the next
            // ticks must not use an engine that was just stopped.
            engines = fresh;
            if let Some(found) = engines.iter().find(|eng| eng.pid_engine == pid_engine) {
                let eng = engine_copy(found);
                let (reason, numbers) = match action {
                    Action::StopRam { second, .. } => (
                        "ram".to_string(),
                        format!(
                            "engine {} ram {} MiB limit {} MiB{}",
                            eng.pid_engine,
                            ram_mib.unwrap_or(0),
                            limits.ram_mib,
                            if second { " (second)" } else { "" }
                        ),
                    ),
                    Action::StopCard { card, .. } => {
                        let free = cards
                            .iter()
                            .find(|sample| sample.index == card)
                            .map(|sample| sample.free_mib.to_string())
                            .unwrap_or_else(|| "?".to_string());
                        (
                            format!("card {}", card),
                            format!(
                                "engine {} card {} free {} MiB limit {} MiB",
                                eng.pid_engine, card, free, limits.card_mib
                            ),
                        )
                    }
                };
                stopping.lock().unwrap().insert(eng.pid_engine);
                // Only after a card stop the guard brings the engine back:
                // the stop thread starts tools/engine_return.sh once
                // stop_engine has returned. The port comes from the server's
                // cmdline in /proc, read before the stop kills the server;
                // a RAM stop never starts it, and without a port one log
                // line says so and nothing is started.
                let return_cmd: Option<(PathBuf, String, String)> = match &action {
                    Action::StopRam { .. } => None,
                    Action::StopCard { .. } => {
                        let cmdline = std::fs::read(
                            root.join(eng.pid_server.to_string()).join("cmdline"),
                        )
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default();
                        match listen_port(&cmdline) {
                            Some(port) => match return_script() {
                                Some(script) => {
                                    Some((script, gpu_arg(&eng.gpus), port.to_string()))
                                }
                                None => {
                                    append_log(
                                        &log,
                                        &format!(
                                            "{} engine {}: no path for the return script; nothing started",
                                            now_str(),
                                            eng.pid_engine
                                        ),
                                    );
                                    None
                                }
                            },
                            None => {
                                append_log(
                                    &log,
                                    &format!(
                                        "{} engine {}: no --listen port in the server cmdline; nothing started",
                                        now_str(),
                                        eng.pid_engine
                                    ),
                                );
                                None
                            }
                        }
                    }
                };
                let stop_root = root.clone();
                let stop_stopping = stopping.clone();
                let return_log = log.clone();
                thread::spawn(move || {
                    stop_engine(&eng, &stop_root);
                    stop_stopping.lock().unwrap().remove(&eng.pid_engine);
                    if let Some((script, gpu, port)) = return_cmd {
                        // Detached from the guard: its output goes to the
                        // guard log and the main loop never waits for it;
                        // this thread waits for the child, so it never
                        // stays as a zombie.
                        let open = || {
                            std::fs::OpenOptions::new()
                                .create(true)
                                .append(true)
                                .open(&return_log)
                        };
                        match (open(), open()) {
                            (Ok(out), Ok(err)) => {
                                match Command::new(&script)
                                    .args([gpu, port])
                                    .stdout(Stdio::from(out))
                                    .stderr(Stdio::from(err))
                                    .spawn()
                                {
                                    Ok(mut child) => {
                                        let _ = child.wait();
                                    }
                                    Err(e) => append_log(
                                        &return_log,
                                        &format!(
                                            "{} return {}: spawn failed: {}",
                                            now_str(),
                                            script.display(),
                                            e
                                        ),
                                    ),
                                }
                            }
                            (Err(e), _) | (_, Err(e)) => append_log(
                                &return_log,
                                &format!(
                                    "{} return {}: the guard log cannot be opened for the script: {}",
                                    now_str(),
                                    script.display(),
                                    e
                                ),
                            ),
                        }
                    }
                });
                append_log(&log, &format!("{} stop: {} {}", now_str(), reason, numbers));
                // Who uses the card after the stop: a thread runs nvidia-smi
                // pmon and logs one line; the stop never waits for it. An
                // nvidia-smi error writes "users: unknown".
                let users_log = log.clone();
                thread::spawn(move || {
                    let line = match Command::new("nvidia-smi")
                        .args(["pmon", "-c", "1", "-s", "m"])
                        .output()
                    {
                        Ok(out) if out.status.success() => {
                            users_line(&String::from_utf8_lossy(&out.stdout))
                        }
                        _ => format!("{} users: unknown", now_str()),
                    };
                    append_log(&users_log, &line);
                });
                notify(&format!("{} {}", reason, numbers));
            }
        }

        tick += 1;
        thread::sleep(Duration::from_secs(1));
    }

    // One line at the end with the lowest RAM and the lowest free memory
    // of each card.
    let mut summary = format!(
        "{} guard exit: lowest ram {}",
        now_str(),
        min_ram
            .map(|m| format!("{} MiB", m))
            .unwrap_or_else(|| "none".to_string())
    );
    if min_free.is_empty() {
        summary.push_str("; lowest free card: none");
    } else {
        let parts: Vec<String> = min_free
            .iter()
            .map(|(index, free)| format!("card {}: {} MiB", index, free))
            .collect();
        summary.push_str(&format!("; lowest free {}", parts.join(", ")));
    }
    append_log(&log, &summary);
}

#[cfg(test)]
mod tests {
    use super::{listen_port, return_script_from, users_line};

    #[test]
    fn listen_port_reads_the_listen_flag() {
        // "--listen HOST:PORT" among NUL-separated tokens.
        let cmdline = "engine-server\0--listen\00.0.0.0:8080\0--model\0x\0";
        assert_eq!(listen_port(cmdline), Some(8080));
        // No --listen flag, flag without its argument, argument without a
        // port: nothing.
        assert_eq!(listen_port("engine-server\0--model\0x\0"), None);
        assert_eq!(listen_port("engine-server\0--listen\0"), None);
        assert_eq!(listen_port("engine-server\0--listen\0localhost\0"), None);
    }

    #[test]
    fn users_line_sorts_caps_and_skips() {
        // Nine processes on card 0 (one with "-" memory, one hidden by the
        // cap of 8) and one on card 1; the header lines start with "#".
        let mut text = String::from(
            "# gpu        pid    type   sm   mem    enc    dec    command\n\
             # Idx        name     g    %      %      %      %    name\n\
                 0        11     C      0     316     0      0 firefox\n\
                 0        12     C      0     641     0      0 gnome-shell\n\
                 0        13     C      0       -     0      0 ghost\n",
        );
        for i in 1..=7 {
            text.push_str(&format!("    0        {}     C      0       {}     0      0 p{}\n", 20 + i, i, i));
        }
        text.push_str("    1        40     C      0      12     0      0 small\n");
        let line = users_line(&text);
        // Card 0: largest first, at most 8, the "-" row skipped; card 1 last.
        assert!(line.ends_with(
            "users: card 0: gnome-shell 641 MiB, firefox 316 MiB, p7 7 MiB, p6 6 MiB, p5 5 MiB, p4 4 MiB, p3 3 MiB, p2 2 MiB, card 1: small 12 MiB"
        ), "got: {}", line);
        // The line starts with the house timestamp.
        let prefix = &line[..line.find(" users:").unwrap()];
        assert_eq!(prefix.len(), 19, "got: {}", line);
    }

    #[test]
    fn return_script_from_goes_three_up_from_the_binary() {
        // /r/target/release/engine-guard: the repo root is three parents up,
        // so the script is /r/tools/engine_return.sh, never /r/target/tools/.
        let exe = std::path::Path::new("/r/target/release/engine-guard");
        assert_eq!(
            return_script_from(exe),
            Some(std::path::PathBuf::from("/r/tools/engine_return.sh"))
        );
    }
}