use crate::decision::{CardSample, Engine};
use std::path::Path;

/// One parsed /proc/<pid>/stat: comm (field 2, without parens, trimmed),
/// state (when the line carries one), ppid and starttime (field 22).
struct StatInfo {
    comm: String,
    state: Option<String>,
    ppid: i32,
    start: u64,
}

/// Parse root/<pid>/stat. The comm is field 2 in parens and may contain
/// spaces or parens itself, so anchor on the first '(' and the last ')'.
/// After the comm the real line is: state ppid ... starttime, i.e. with the
/// state field ppid is the second remainder field and starttime the 20th;
/// fixtures that omit the state field have ppid first and starttime 19th.
/// A single non-numeric first remainder field is the state.
fn stat_info(root: &Path, pid: i32) -> Option<StatInfo> {
    let text = std::fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close < open + 1 {
        return None;
    }
    let comm = text[open + 1..close].trim().to_string();
    let fields: Vec<&str> = text[close + 1..].trim().split_whitespace().collect();
    let has_state = fields
        .first()
        .map(|f| f.chars().count() == 1 && f.parse::<i64>().is_err())
        .unwrap_or(false);
    let (state, ppid, start) = if has_state && fields.len() >= 20 {
        (
            Some(fields[0].to_string()),
            fields[1].parse().ok()?,
            fields[19].parse().ok()?,
        )
    } else if !has_state && fields.len() >= 19 {
        (None, fields[0].parse().ok()?, fields[18].parse().ok()?)
    } else {
        return None;
    };
    Some(StatInfo {
        comm,
        state,
        ppid,
        start,
    })
}

/// MemAvailable from root/meminfo: the value is kB, return MiB.
/// Missing file or missing line gives None.
pub fn meminfo_available_mib(root: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(root.join("meminfo")).ok()?;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("MemAvailable:") {
            let kb: u64 = fields.next()?.parse().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

/// Starttime (field 22) of root/<pid>/stat; None when unreadable.
pub fn stat_start_ticks(root: &std::path::Path, pid: i32) -> Option<u64> {
    stat_info(root, pid).map(|s| s.start)
}

/// True when the pid still has a readable stat that is not a zombie (Z).
/// Falls back to kill(pid, 0) when the stat cannot be read.
pub(crate) fn stat_alive(root: &std::path::Path, pid: i32) -> bool {
    match stat_info(root, pid) {
        Some(info) => info.state.as_deref() != Some("Z"),
        None => unsafe { libc::kill(pid, 0) == 0 },
    }
}

/// Numeric process directories under root, sorted.
fn numeric_pids(root: &std::path::Path) -> Vec<i32> {
    let mut pids = Vec::new();
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(pid) = name.parse::<i32>() {
                    pids.push(pid);
                }
            }
        }
    }
    pids.sort_unstable();
    pids
}

/// NUL-separated cmdline of pid as one string; empty when unreadable.
fn read_cmdline(root: &Path, pid: i32) -> String {
    std::fs::read(root.join(pid.to_string()).join("cmdline"))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// The argument after "--gpu" in cmdline: a comma list of u32.
fn parse_gpus(cmdline: &str) -> Option<Vec<u32>> {
    let tokens: Vec<&str> = cmdline.split('\0').collect();
    for (i, token) in tokens.iter().enumerate() {
        if *token == "--gpu" {
            let arg = tokens.get(i + 1)?;
            let mut gpus = Vec::new();
            for part in arg.split(',') {
                gpus.push(part.trim().parse::<u32>().ok()?);
            }
            if gpus.is_empty() {
                return None;
            }
            return Some(gpus);
        }
    }
    None
}

/// Engines in root: comm basalt-e5 whose ppid has comm engine-server and
/// whose grandparent is a bash running engine_watch.sh. Cards come from the
/// --gpu argument of basalt-e5. Broken chains are skipped, and so is an
/// engine whose start times cannot all be read.
pub fn find_engines(root: &std::path::Path) -> Vec<Engine> {
    let mut engines = Vec::new();
    for pid in numeric_pids(root) {
        let Some(engine_stat) = stat_info(root, pid) else {
            continue;
        };
        if engine_stat.comm != "basalt-e5" {
            continue;
        }
        let pid_server = engine_stat.ppid;
        let Some(server_stat) = stat_info(root, pid_server) else {
            continue;
        };
        if server_stat.comm != "engine-server" {
            continue;
        }
        let pid_watch = server_stat.ppid;
        let Some(watch_stat) = stat_info(root, pid_watch) else {
            continue;
        };
        if watch_stat.comm != "bash" {
            continue;
        }
        if !read_cmdline(root, pid_watch).contains("engine_watch.sh") {
            continue;
        }
        let Some(gpus) = parse_gpus(&read_cmdline(root, pid)) else {
            continue;
        };
        engines.push(Engine {
            pid_watch,
            pid_server,
            pid_engine: pid,
            gpus,
            start_watch: watch_stat.start,
            start_server: server_stat.start,
            start_engine: engine_stat.start,
        });
    }
    engines
}

/// True when any process is a bash whose cmdline holds engine_watch.sh,
/// with or without an engine under it.
pub fn watcher_running(root: &std::path::Path) -> bool {
    for pid in numeric_pids(root) {
        let Some(info) = stat_info(root, pid) else {
            continue;
        };
        if info.comm == "bash" && read_cmdline(root, pid).contains("engine_watch.sh") {
            return true;
        }
    }
    false
}

/// One line of `nvidia-smi --query-gpu=index,memory.free,display_active
/// --format=csv,noheader,nounits`: "0, 1234, Enabled". Wrong field count or
/// non-numeric index/free give None; display_active is Enabled/Disabled.
pub fn parse_smi_line(line: &str) -> Option<CardSample> {
    let fields: Vec<&str> = line.split(',').collect();
    if fields.len() != 3 {
        return None;
    }
    let index = fields[0].trim().parse::<u32>().ok()?;
    let free_mib = fields[1].trim().parse::<u64>().ok()?;
    let display = match fields[2].trim() {
        "Enabled" => true,
        "Disabled" => false,
        _ => return None,
    };
    Some(CardSample {
        index,
        free_mib,
        display,
    })
}

/// Write the decimal value to /proc/<pid>/oom_score_adj.
pub fn write_oom_score_adj(pid: i32, value: i32) -> std::io::Result<()> {
    std::fs::write(
        format!("/proc/{}/oom_score_adj", pid),
        value.to_string(),
    )
}