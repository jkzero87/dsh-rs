//! runcmd — the `run` subcommand: the plan through pair::run. Before
//! anything starts, the two engines answer on their URLs: each URL that
//! starts with http:// gets a TCP connection to its host and port, with a
//! limit of 2 seconds, port 80 when the URL has none. The main repo
//! is checked before anything starts: on branch main, with no changes in
//! tracked files, naming them; then nothing has been spent. The copies under
//! home are reused when a run stopped halfway, and before the pair starts a
//! and b are brought back to branch main at what the main repo has now, so
//! a home cut halfway starts clean. The identity of the commits is the
//! user's: it is set in the copies only when git config gives nothing there.
//! Every option is optional with the default of [`crate::defaults`], and the
//! positional PLAN is home/plan.json when it is missing: with no --check,
//! the join checks come from .dsh-pair.json in the repo root — each a check
//! that always runs, or one with the paths that decide when a join runs it.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::checks::sandbox_check;
use crate::events;
use crate::hands::Hands;
use crate::pair;
use crate::plan::Plan;
use crate::worker::PairWorker;
use crate::State;

/// The usage of the subcommand.
const USAGE: &str = "usage: dsh-pair run [--repo DIR] [--home DIR] [--agent-bin FILE] [--url-a URL] [--url-b URL] [--check \"COMMAND\"]... [--limit-min N] [PLAN]";

/// The `run` subcommand.
pub fn cmd(args: Vec<String>) -> Result<(), String> {
    let (repo, home, bin, url_a, url_b, checks, limit_min, plan_path) = parse(&args)?;
    // The absolute repo: the prompt rewrite of the copy steps matches the
    // repo path in its absolute form.
    let repo = std::path::absolute(repo.as_str())
        .map_err(|e| format!("cannot make {} absolute: {e}", repo))?;
    let home = Path::new(&home);
    // Before anything starts and before the copies are touched, the two
    // engines must answer: each URL that starts with http:// gets a TCP
    // connection to its host and port, with a limit of 2 seconds, port 80
    // when the URL has none. A URL that does not start with http:// is not
    // checked: the tests use fake ones.
    let mut missing: Vec<String> = Vec::new();
    for (name, url) in [("A", &url_a), ("B", &url_b)] {
        if let Some(target) = http_target(url)
            && let Err(e) = connect(&target)
        {
            missing.push(format!("no engine for {name} at {url}: {e}"));
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "{}; start it with tools/manifiestate_two",
            missing.join("; ")
        ));
    }
    // Before anything starts: the main repo must be on branch main with no
    // changes in tracked files, naming them. Then nothing has been spent.
    let branch = git(&repo, &["branch", "--show-current"])?;
    if branch.trim() != "main" {
        return Err(format!(
            "the main repo is not on branch main: it is on {}",
            branch.trim()
        ));
    }
    let status = git(&repo, &["status", "--porcelain"])?;
    let changes: Vec<String> = status
        .lines()
        .filter(|line| !line.starts_with("??"))
        .map(|line| line[3..].to_string())
        .collect();
    if !changes.is_empty() {
        return Err(format!(
            "the main repo has changes in tracked files: {}",
            changes.join(", ")
        ));
    }
    let text = std::fs::read_to_string(&plan_path)
        .map_err(|e| format!("cannot read {}: {e}", plan_path))?;
    let plan = Plan::parse(&text).map_err(|faults| faults.join("\n"))?;
    let hands = Hands::open(&repo, home)?;
    // A home cut halfway starts clean: a and b come back to branch main at
    // what the main repo has now, with nothing left over. Each copy first
    // fetches origin main, so the commit is there; reset then aborts a
    // rebase or a cherry-pick in progress, checks main out forced, hard
    // resets to the commit and cleans; ignored files such as target/ stay.
    // The join copy starts clean by itself: a join checks it out and cleans
    // it before every pick.
    for agent in [crate::Agent::A, crate::Agent::B] {
        let dir = hands.copy(agent);
        git(&dir, &["fetch", "origin", "main"])?;
        hands.reset(agent, "origin/main")?;
    }
    // The identity of the commits is the user's: it is set in the copies
    // only when git config gives nothing there. git config exits 1 when
    // the key is not set — nothing there — and the identity of dsh-pair
    // is set then; any other git error stays an Err.
    for name in ["a", "b", "join"] {
        let dir = home.join(name);
        let email = config_get(&dir, "user.email")?;
        if email.map(|e| e.trim().is_empty()).unwrap_or(true) {
            git(&dir, &["config", "user.name", "dsh-pair"])?;
            git(&dir, &["config", "user.email", "dsh-pair@localhost"])?;
        }
    }
    let board = plan
        .board()
        .map_err(|e| format!("the plan does not fit the board: {e:?}"))?;
    let limit = Duration::from_secs(60 * limit_min);
    let checks: Vec<_> = checks
        .iter()
        .map(|check| {
            let mut sandboxed = sandbox_check(home, &check.run, limit);
            // A --check value has no paths and always runs; a check of the
            // file carries its paths.
            sandboxed.paths = check.paths.clone();
            sandboxed
        })
        .collect();
    let worker = PairWorker::new(
        &plan,
        std::path::PathBuf::from(&bin),
        [url_a, url_b],
        home.to_path_buf(),
        Some(limit),
        repo,
    );
    // events.jsonl starts empty in each run. The old result of a former run
    // goes away at this same point: this run has no result until pair::run
    // returns Ok.
    std::fs::create_dir_all(home).map_err(|e| format!("cannot make {}: {e}", home.display()))?;
    let _ = std::fs::remove_file(home.join("result.json"));
    std::fs::write(home.join("events.jsonl"), b"")
        .map_err(|e| format!("cannot write events.jsonl: {e}"))?;
    // run.json describes this run: when it started, its pid and the plan as
    // read from the plan file. A failure to write is one warning on stderr
    // and the run goes on.
    let started_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let run_json = serde_json::json!({
        "started_at_ms": started_at_ms,
        "pid": std::process::id(),
        "plan": serde_json::to_value(&plan).unwrap_or(serde_json::Value::Null),
    });
    write_json_atomic(&home.join("run.json"), &run_json, "run.json");
    let start = Instant::now();
    let on_event = events::sink(home, start);
    let summary = pair::run(&hands, board, &worker, &checks, limit, &on_event)?;
    // result.json describes the run that just ended: the minutes, the ids
    // that joined, the counts and the stopped text or null. Written when
    // pair::run returns Ok, through a temporary file and a rename; a failure
    // to write is one warning on stderr and the run goes on.
    let joined: Vec<usize> = (0..summary.board.len())
        .filter(|&t| summary.board.state(t) == State::Joined)
        .collect();
    let result_json = serde_json::json!({
        "minutes": start.elapsed().as_secs_f64() / 60.0,
        "joined": joined,
        "joins": summary.joins,
        "reviews": summary.reviews,
        "fixes": summary.fixes,
        "stopped": summary.stopped,
    });
    write_json_atomic(&home.join("result.json"), &result_json, "result.json");
    println!(
        "minutes {:.1}",
        start.elapsed().as_secs_f64() / 60.0
    );
    println!("tasks joined {}", joined.len());
    println!("joins {}", summary.joins);
    println!("reviews {}", summary.reviews);
    println!("fixes {}", summary.fixes);
    println!(
        "stopped {}",
        summary.stopped.as_deref().unwrap_or("none")
    );
    // The program exits with 1 when the run stopped or a task is not Joined.
    if let Some(why) = &summary.stopped {
        return Err(format!("the run stopped: {why}"));
    }
    let not_joined: Vec<String> = (0..summary.board.len())
        .filter(|&t| summary.board.state(t) != State::Joined)
        .map(|t| format!("{} ({:?})", summary.board.task(t).title, summary.board.state(t)))
        .collect();
    if !not_joined.is_empty() {
        return Err(format!("tasks not joined: {}", not_joined.join(", ")));
    }
    Ok(())
}

/// Writes `json` to `path` through a temporary file beside it and a rename,
/// so a crash mid-write never leaves half a file behind. A failure to write
/// is one warning on stderr and the run goes on. Shared with plancmd for
/// planning.json.
pub(crate) fn write_json_atomic(path: &Path, json: &serde_json::Value, what: &str) {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    let result = serde_json::to_string(json)
        .map_err(|e| e.to_string())
        .and_then(|text| {
            std::fs::write(&tmp, text)
                .map_err(|e| e.to_string())
                .and_then(|_| std::fs::rename(&tmp, path).map_err(|e| e.to_string()))
        });
    if let Err(e) = result {
        eprintln!("dsh-pair: cannot write {what}: {e}");
    }
}

/// The arguments: --repo DIR, --home DIR, --agent-bin FILE, --url-a URL,
/// --url-b URL, --check COMMAND (repeatable) and --limit-min N, all
/// optional with the defaults of [`crate::defaults`], and one optional
/// positional PLAN: home/plan.json when it is missing. The one parser of
/// [`crate::args`] reads them: an Err naming the second positional when
/// there are two, an Err naming an unknown option with the usage, and the
/// usage when a flag's value is missing. The checks: --check given wins and
/// the file is not read at all — those checks have no paths, they always
/// run; with no --check, the checks of .dsh-pair.json in the repo root
/// become the join checks, each with the paths of its object when it has
/// one, and its limit_min replaces the default 60 only when --limit-min is
/// not given.
fn parse(args: &[String]) -> Result<(String, String, String, String, String, Vec<crate::defaults::FileCheck>, u64, String), String> {
    let parsed = crate::args::parse_optional(
        args,
        &[
            "--repo",
            "--home",
            "--agent-bin",
            "--url-a",
            "--url-b",
            "--check",
            "--limit-min",
        ],
        USAGE,
    )?;
    let home = match crate::args::last_of(&parsed, "--home") {
        Some(home) => home,
        None => crate::defaults::default_home(std::env::var("HOME").ok())?.display().to_string(),
    };
    let repo = match crate::args::last_of(&parsed, "--repo") {
        Some(repo) => repo,
        None => crate::defaults::default_repo(&current_dir()?).display().to_string(),
    };
    let bin = match crate::args::last_of(&parsed, "--agent-bin") {
        Some(bin) => bin,
        None => crate::defaults::default_agent_bin(&current_exe()?).display().to_string(),
    };
    let url_a = crate::args::last_of(&parsed, "--url-a")
        .unwrap_or_else(|| crate::defaults::DEFAULT_URL_A.to_string());
    let url_b = crate::args::last_of(&parsed, "--url-b")
        .unwrap_or_else(|| crate::defaults::DEFAULT_URL_B.to_string());
    let given = crate::args::values_of(&parsed, "--check");
    let (file_checks, file_limit, _ahead) = if given.is_empty() {
        crate::defaults::read_checks(Path::new(&repo))?
    } else {
        (Vec::new(), None, false)
    };
    let checks = if given.is_empty() {
        file_checks
    } else {
        // A --check value is a check that always runs: no paths.
        given
            .into_iter()
            .map(|run| crate::defaults::FileCheck {
                run,
                paths: Vec::new(),
            })
            .collect()
    };
    let limit_min = match crate::args::last_of(&parsed, "--limit-min") {
        Some(v) => v
            .parse()
            .map_err(|e| format!("--limit-min {v}: {e}"))?,
        None => file_limit.unwrap_or(crate::defaults::DEFAULT_LIMIT_MIN),
    };
    let plan_path = parsed.positional.unwrap_or_else(|| {
        crate::defaults::default_plan_out(Path::new(&home)).display().to_string()
    });
    Ok((
        repo,
        home,
        bin,
        url_a,
        url_b,
        checks,
        limit_min,
        plan_path,
    ))
}

/// The current dir, a failure as an Err naming it.
fn current_dir() -> Result<std::path::PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("current_dir: {e}"))
}

/// The running program, a failure as an Err naming it.
fn current_exe() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("current_exe: {e}"))
}

/// Runs git in `dir`; Ok carries git's stdout, Err carries git's own text.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_out(dir, args)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(fail_text(args, &out))
    }
}

/// git config <key> in `dir`: Ok(None) when the key is not set — git
/// exits 1 and says nothing — and Ok(Some) with git's stdout when it is
/// set. Any other git error is an Err with git's own text.
fn config_get(dir: &Path, key: &str) -> Result<Option<String>, String> {
    let out = git_out(dir, &["config", key])?;
    match out.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).into_owned())),
        Some(1) => Ok(None),
        _ => Err(fail_text(&["config", key], &out)),
    }
}

/// git in `dir` with separate arguments, never through a shell; the output,
/// and a spawn failure as an Err.
fn git_out(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run git in {}: {e}", dir.display()))
}

/// The error text of a failed git run: git's own text, with the command.
fn fail_text(args: &[&str], out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let text = if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        format!("exited with {}", out.status)
    };
    format!("git {}: {text}", args.join(" "))
}

/// The host and port of a URL that starts with http://, port 80 when the
/// URL has none. None for any other URL: those are not checked.
fn http_target(url: &str) -> Option<String> {
    let rest = url.strip_prefix("http://")?;
    let hostport = rest.split(['/', '?', '#']).next()?.to_string();
    if hostport.is_empty() {
        return None;
    }
    let has_port = hostport.rsplit_once(':').is_some_and(|(_, port)| {
        !port.is_empty() && port.chars().all(|c| c.is_ascii_digit())
    });
    Some(if has_port {
        hostport
    } else {
        format!("{hostport}:80")
    })
}

/// A TCP connection to `target` ("host:port"), with a limit of 2 seconds
/// per address; Ok when one answers, Err with the reason when none does.
fn connect(target: &str) -> Result<(), String> {
    let addrs = target.to_socket_addrs().map_err(|e| e.to_string())?;
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e.to_string()),
        }
    }
    Err(last.unwrap_or_else(|| "no address".to_string()))
}