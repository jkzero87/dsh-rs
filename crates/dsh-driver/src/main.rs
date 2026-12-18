//! dsh-drive: Rust SDK driver (piece 5, step 2).
//!
//! Reproduces tools/sdk_probe.py exactly: drives one real prompt through
//! dsh's SDK protocol (newline-delimited JSON-RPC 2.0 over the runtime's
//! stdin/stdout) and records every frame, in both directions, with a
//! millisecond timestamp, so it can be checked against the Python oracle.
//!
//! Sequence: initialize -> session/prompt -> session/wait -> shutdown.
//! Server requests are answered conservatively: approval/request -> rejected,
//! user-question/ask -> cancelled (the probe prompt needs no tools).
//!
//! The Basalt API key is read from ~/.config/llama/api_key into the child's
//! environment; it is never written to disk or printed.
//!
//! `--server PATH` drives a dsh-rs binary instead of the dsh runtime: it
//! spawns `PATH serve --base-url ...`, skips every node/tsx check, tolerates
//! the `shutdown` -32601 (dsh-rs serve ends on stdin close), and then closes
//! stdin so the server exits.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

const PROVIDER: &str = "basalt-local";
const MODEL: &str = "qwen4-35b-a3b-nvfp4";
const DEFAULT_PROMPT: &str = "Reply with exactly one word: ok. Do not call any tool.";
const EFFORTS: [&str; 3] = ["low", "high", "xhigh"];

/// Provider rows copied from local-llm-lab manos/dsh-basalt.overlay.yml (no
/// secret: the key comes from the env). Byte-identical to the PATCH string in
/// tools/sdk_probe.py.
const PATCH: &str = r#"- id: llm-pi-ai
  config:
    providers:
      basalt-local:
        displayName: basalt-local
        apiKeyEnv: LLAMACPP_LOCAL_API_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:8094/v1
        streamIdleTimeoutMs: 900000
        compat:
          supportsReasoningEffort: true
        models:
          - id: qwen4-35b-a3b-nvfp4
            name: "Qwen4 35B-A3B NVFP4 · Basalt 92K"
            contextWindow: 94208
            maxTokens: 16384
            input: [ text, image ]
            reasoningEfforts:
              off: "off"
              low: low
              high: high
              xhigh: xhigh
- id: agent-default-model
  config:
    provider: basalt-local
    model: qwen4-35b-a3b-nvfp4
    reasoningEffort: high
"#;

/// PATCH with the provider line "        baseURL: http://127.0.0.1:8094/v1"
/// rewritten to point at `base_url`. The PATCH constant itself is untouched.
fn patch_text(base_url: &str) -> String {
    PATCH.replace(
        "        baseURL: http://127.0.0.1:8094/v1\n",
        &format!("        baseURL: {base_url}\n"),
    )
}

/// PATCH with `base_url` rewritten plus one patch operation appended per
/// comma-separated row id: `- id: <row>` with `disabled: true`. That is the
/// shape a bundle patch uses to disable an existing row of another bundle
/// (e.g. web-app's `- id: workflow-ptc` / `disabled: true`). Same YAML style
/// as the existing PATCH rows.
fn patch_text_with_disabled_rows(base_url: &str, rows: &str) -> String {
    let ids: Vec<&str> = rows.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
    let mut out = patch_text(base_url);
    for id in ids {
        out.push_str(&format!("- id: {id}\n  disabled: true\n"));
    }
    out
}

fn main() {
    std::process::exit(run());
}

// ---------------------------------------------------------------------------
// Python-compatible JSON serialization
// ---------------------------------------------------------------------------

/// json.dumps(v, ensure_ascii=False): compact with Python's default
/// separators (", " and ": "), UTF-8 kept as-is.
fn py_json(v: &Value) -> String {
    let mut out = String::new();
    py_write(v, &mut out);
    out
}

fn py_write(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                out.push_str(&py_float(f));
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => py_write_string(s, out),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_write(item, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            out.push('{');
            for (i, (k, val)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                py_write_string(k, out);
                out.push_str(": ");
                py_write(val, out);
            }
            out.push('}');
        }
    }
}

fn py_write_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// repr() of a float as json.dumps would print it: shortest round-trip,
/// always with a fractional part (Python prints 123.0, Rust prints 123).
fn py_float(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 1e16 {
        format!("{v:.1}")
    } else {
        format!("{v}")
    }
}

/// Python round(v, ndigits): round to `digits` decimal places.
fn round_to(v: f64, digits: f64) -> f64 {
    (v * digits).round() / digits
}

/// pathlib.Path.as_uri() equivalent: urllib.parse.quote with safe="/".
/// A byte stays as-is ONLY if it is an ASCII letter, an ASCII digit, or one
/// of - . _ ~ / ; every other byte (including : @ ! $ & ' ( ) * + , ; = space
/// and every non-ASCII byte) becomes %XX with uppercase hex. Iterates over bytes.
fn file_uri(p: &Path) -> String {
    let mut out = String::from("file://");
    for b in p.as_os_str().as_encoded_bytes() {
        let c = *b as char;
        let safe = c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '/');
        if safe {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Path.with_suffix(".stderr.txt"): replace the last extension.
fn with_stderr_suffix(p: &Path) -> PathBuf {
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(format!("{stem}.stderr.txt")),
        _ => PathBuf::from(format!("{stem}.stderr.txt")),
    }
}

// ---------------------------------------------------------------------------
// Argument parsing (hand-rolled, like the task requires; no clap)
// ---------------------------------------------------------------------------

struct Args {
    prompt: String,
    effort: String,
    out: PathBuf,
    home: PathBuf,
    timeout: i64,
    base_url: String,
    disable_rows: Option<String>,
    /// The dsh-rs binary to drive instead of the dsh runtime: `--server PATH`
    /// spawns `PATH serve --base-url ...` and skips every node/tsx check.
    server: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let repo = std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?;
    let mut args = Args {
        prompt: DEFAULT_PROMPT.to_string(),
        effort: "low".to_string(),
        out: repo.join("scratch").join("sdk-drive-frames.jsonl"),
        home: repo.join("scratch").join("sdk-home"),
        timeout: 600,
        base_url: "http://127.0.0.1:8094/v1".to_string(),
        disable_rows: None,
        server: None,
    };
    let argv: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut i = 0;
    while i < argv.len() {
        let text = argv[i].to_string_lossy().into_owned();
        let (name, inline) = match text.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (text.clone(), None),
        };
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                match argv.get(i) {
                    Some(v) => v.to_string_lossy().into_owned(),
                    None => return Err(format!("argument {name}: expected one argument")),
                }
            }
        };
        match name.as_str() {
            "--prompt" => args.prompt = value,
            "--effort" => args.effort = value,
            "--out" => args.out = PathBuf::from(value),
            "--home" => args.home = PathBuf::from(value),
            "--timeout" => {
                args.timeout = value
                    .parse::<i64>()
                    .map_err(|_| format!("argument --timeout: invalid int value: '{value}'"))?;
            }
            "--base-url" => args.base_url = value,
            "--server" => args.server = Some(PathBuf::from(value)),
            "--disable-rows" => {
                if value.trim().is_empty() {
                    return Err("argument --disable-rows: expected a non-empty comma-separated row id list".to_string());
                }
                args.disable_rows = Some(value);
            }
            other => return Err(format!("unrecognized arguments: {other}")),
        }
        i += 1;
    }
    if !EFFORTS.contains(&args.effort.as_str()) {
        return Err(format!(
            "argument --effort: invalid choice: '{}' (choose from {})",
            args.effort,
            EFFORTS.join(", ")
        ));
    }
    Ok(args)
}

// ---------------------------------------------------------------------------
// Wire: log file + child stdin, both serialized behind Mutexes
// ---------------------------------------------------------------------------

struct Driver {
    t0: Instant,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    log: Arc<Mutex<File>>,
    pending: Arc<Mutex<HashMap<i64, Sender<Value>>>>,
    done: Arc<(Mutex<bool>, Condvar)>,
    next_id: AtomicI64,
}

fn write_locked(file: &Mutex<File>, bytes: &[u8]) {
    let mut guard = file.lock().unwrap_or_else(|p| p.into_inner());
    let _ = guard.write_all(bytes);
    let _ = guard.flush();
}

impl Driver {
    fn stamp_ms(&self) -> f64 {
        self.t0.elapsed().as_secs_f64() * 1000.0
    }

    /// Wire.stamp(): milliseconds since start, rounded to 3 decimals.
    fn stamp_rounded(&self) -> f64 {
        round_to(self.stamp_ms(), 1000.0)
    }

    /// Wire.log(): one JSON line {"t_ms": ..., "dir": ..., "frame": ...}.
    fn log_frame(&self, direction: &str, frame: &Value) {
        let line = format!(
            "{{\"t_ms\": {}, \"dir\": \"{direction}\", \"frame\": {}}}\n",
            py_float(self.stamp_rounded()),
            py_json(frame)
        );
        write_locked(&self.log, line.as_bytes());
    }

    /// Wire.send(): log the frame, then write it to the child's stdin.
    fn send(&self, frame: &Value) {
        self.log_frame("out", frame);
        let mut line = py_json(frame);
        line.push('\n');
        let mut guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(stdin) = guard.as_mut() {
            let _ = stdin.write_all(line.as_bytes());
            let _ = stdin.flush();
        }
    }

    /// Closes the child's stdin: a server ends when its input ends. Used
    /// after the tolerated `shutdown` error of dsh-rs serve.
    fn close_stdin(&self) {
        let mut guard = self.stdin.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }

    /// Wire.request(): send a JSON-RPC request and wait for its response.
    fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout_s: i64,
    ) -> Result<(Option<Value>, f64), String> {
        let rid = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(rid, tx);

        let mut frame = Map::new();
        frame.insert("jsonrpc".into(), json!("2.0"));
        frame.insert("id".into(), json!(rid));
        frame.insert("method".into(), json!(method));
        if let Some(params) = params {
            frame.insert("params".into(), params);
        }
        let frame = Value::Object(frame);

        let start = self.stamp_ms();
        self.send(&frame);
        let reply = match rx.recv_timeout(Duration::from_secs(timeout_s.max(0) as u64)) {
            Ok(reply) => reply,
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&rid);
                return Err(format!("{method}: no response in {timeout_s} s"));
            }
        };
        if let Some(obj) = reply.as_object() {
            if obj.contains_key("error") {
                let detail = py_json(&obj["error"]);
                let detail: String = detail.chars().take(500).collect();
                return Err(format!("{method} failed: {detail}"));
            }
        }
        let elapsed = self.stamp_ms() - start;
        Ok((reply.get("result").cloned(), elapsed))
    }

    /// Wire.answer(): reply to a server request (frame with id + method).
    fn answer(&self, frame: &Value) {
        let obj = match frame.as_object() {
            Some(obj) => obj,
            None => return,
        };
        let id = obj.get("id").cloned().unwrap_or(Value::Null);
        let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
        let reply = match method {
            "approval/request" => {
                json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": "rejected"}})
            }
            "user-question/ask" => {
                json!({"jsonrpc": "2.0", "id": id, "result": {"cancelled": true}})
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("probe does not handle {other}")}
            }),
        };
        self.send(&reply);
    }

    /// Wire.read_loop(): parse every stdout line, log it, answer server
    /// requests, and hand responses to the main thread through the channel.
    fn read_loop(&self, mut reader: BufReader<ChildStdout>) {
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&buf);
            let line = text.trim();
            if line.is_empty() {
                continue;
            }
            let frame = match serde_json::from_str::<Value>(line) {
                Ok(frame) => frame,
                Err(_) => {
                    let truncated: String = line.chars().take(2000).collect();
                    self.log_frame("in-unparsed", &Value::String(truncated));
                    continue;
                }
            };
            self.log_frame("in", &frame);
            let obj = match frame.as_object() {
                Some(obj) => obj,
                None => continue,
            };
            let has_id = obj.contains_key("id");
            let has_method = obj.contains_key("method");
            if has_id && has_method {
                self.answer(&frame);
            } else if has_id {
                if let Some(id) = obj.get("id").and_then(Value::as_i64) {
                    let waiter = self
                        .pending
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(frame);
                    }
                }
            }
        }
        let (flag, cv) = &*self.done;
        let mut guard = flag.lock().unwrap_or_else(|p| p.into_inner());
        *guard = true;
        cv.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Sequence: initialize -> session/prompt -> session/wait -> shutdown
// ---------------------------------------------------------------------------

fn drive_sequence(
    driver: &Driver,
    args: &Args,
    repo: &Path,
    session_id: &str,
    server_mode: bool,
    timings: &mut Vec<(&str, f64)>,
) -> Result<(), String> {
    let repo_str = repo.to_string_lossy().into_owned();

    let (result, ms) = driver.request(
        "initialize",
        Some(json!({
            "cwd": repo_str,
            "provider": PROVIDER,
            "model": MODEL,
            "reasoningEffort": args.effort,
            "approvalRequests": true,
        })),
        60,
    )?;
    timings.push(("initialize_ms", ms));
    println!("initialize -> {}", py_json(&result.unwrap_or(Value::Null)));

    // session/prompt uses the probe's default 600 s receipt timeout.
    let (result, ms) = driver.request(
        "session/prompt",
        Some(json!({
            "sessionId": session_id,
            "contentBlocks": [{"type": "text", "text": args.prompt}],
        })),
        600,
    )?;
    timings.push(("prompt_receipt_ms", ms));
    println!("session/prompt -> {}", py_json(&result.unwrap_or(Value::Null)));

    let (_, ms) = driver.request(
        "session/wait",
        Some(json!({"sessionId": session_id})),
        args.timeout,
    )?;
    timings.push(("wait_ms", ms));

    // dsh-rs serve does not implement `shutdown` (it ends on stdin close):
    // its -32601 is expected in server mode, not a failure.
    match driver.request("shutdown", None, 30) {
        Ok((_, ms)) => timings.push(("shutdown_ms", ms)),
        Err(message) if server_mode => {
            println!("shutdown -> {message} (dsh-rs serve ends on stdin close)")
        }
        Err(message) => return Err(message),
    }
    Ok(())
}

/// subprocess.Popen.wait(timeout=30), then kill on expiry.
fn wait_child(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if start.elapsed() >= limit {
                    let _ = child.kill();
                    return child.wait().ok();
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// threading.Thread.join(timeout=5) for the reader thread.
fn join_reader(driver: &Driver, limit: Duration) {
    let (flag, cv) = &*driver.done;
    let mut guard = flag.lock().unwrap_or_else(|p| p.into_inner());
    let start = Instant::now();
    while !*guard {
        if start.elapsed() >= limit {
            return;
        }
        let (next, _timeout) = match cv.wait_timeout(guard, Duration::from_millis(50)) {
            Ok(pair) => pair,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard = next;
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn run() -> i32 {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("dsh-drive: error: {message}");
            return 2;
        }
    };

    let home_env = match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h),
        None => {
            eprintln!("ERROR: HOME is not set");
            return 1;
        }
    };
    let worktree = home_env
        .join("deepseek-harness-worktrees")
        .join("manos-runtime");
    let node = home_env.join(".local").join("node-current").join("bin").join("node");
    let tsx = worktree
        .join("node_modules")
        .join("tsx")
        .join("dist")
        .join("esm")
        .join("index.mjs");
    let bin = worktree.join("apps").join("cli").join("src").join("bin.ts");
    let tsconfig = worktree.join("tsconfig.json");
    let key_file = home_env.join(".config").join("llama").join("api_key");

    // The dsh-rs server replaces the whole runtime: none of the node paths
    // are needed, only the server binary itself.
    if let Some(server) = &args.server {
        if !server.exists() {
            eprintln!("missing: {}", server.display());
            return 2;
        }
    } else {
        for path in [&node, &tsx, &bin, &tsconfig, &key_file] {
            if !path.exists() {
                eprintln!("missing: {}", path.display());
                return 2;
            }
        }
    }

    let repo = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 1;
        }
    };

    // The patch and the DSH_HOME exist for the dsh runtime only.
    let patch_path = if args.server.is_some() {
        None
    } else {
        if let Err(e) = std::fs::create_dir_all(&args.home) {
            eprintln!("ERROR: cannot create {}: {e}", args.home.display());
            return 1;
        }
        let patch_path = args.home.join("probe-basalt.patch.yml");
        let patch = match &args.disable_rows {
            Some(rows) => patch_text_with_disabled_rows(&args.base_url, rows),
            None => patch_text(&args.base_url),
        };
        if let Err(e) = std::fs::write(&patch_path, &patch) {
            eprintln!("ERROR: cannot write {}: {e}", patch_path.display());
            return 1;
        }
        Some(patch_path)
    };
    if let Some(parent) = args.out.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                eprintln!("ERROR: cannot create {}: {e}", parent.display());
                return 1;
            }
        }
    }

    let key = if args.server.is_some() {
        String::new()
    } else {
        match std::fs::read_to_string(&key_file) {
            Ok(k) => k.trim().to_string(),
            Err(e) => {
                eprintln!("ERROR: cannot read {}: {e}", key_file.display());
                return 1;
            }
        }
    };

    let t0 = Instant::now();
    let stderr_path = with_stderr_suffix(&args.out);
    let stderr_file = match File::create(&stderr_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ERROR: cannot write {}: {e}", stderr_path.display());
            return 1;
        }
    };

    let spawn_result = match &args.server {
        Some(server) => Command::new(server)
            .arg("serve")
            .arg("--base-url")
            .arg(&args.base_url)
            .current_dir(&repo)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file))
            .spawn(),
        None => {
            let patch_path = patch_path.as_ref().expect("the dsh mode writes the patch");
            let tsx_uri = file_uri(&tsx);
            Command::new(&node)
                .arg("--import")
                .arg(&tsx_uri)
                .arg(&bin)
                .arg("--profile")
                .arg("sdk")
                .arg("--patch")
                .arg(patch_path)
                .current_dir(&repo)
                .env("DSH_HOME", &args.home)
                .env("TSX_TSCONFIG_PATH", &tsconfig)
                .env("LLAMACPP_LOCAL_API_KEY", &key)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(stderr_file))
                .spawn()
        }
    };
    let mut child = match spawn_result {
        Ok(child) => child,
        Err(e) => {
            eprintln!("ERROR: cannot start runtime: {e}");
            return 1;
        }
    };

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            eprintln!("ERROR: child stdin unavailable");
            let _ = child.kill();
            return 1;
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            eprintln!("ERROR: child stdout unavailable");
            let _ = child.kill();
            return 1;
        }
    };
    let out_file = match File::create(&args.out) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("ERROR: cannot write {}: {e}", args.out.display());
            let _ = child.kill();
            return 1;
        }
    };

    let driver = Arc::new(Driver {
        t0,
        stdin: Arc::new(Mutex::new(Some(stdin))),
        log: Arc::new(Mutex::new(out_file)),
        pending: Arc::new(Mutex::new(HashMap::new())),
        done: Arc::new((Mutex::new(false), Condvar::new())),
        next_id: AtomicI64::new(1),
    });
    let reader = {
        let d = Arc::clone(&driver);
        thread::spawn(move || d.read_loop(BufReader::new(stdout)))
    };

    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let session_id = format!("probe-{unix_secs}");

    let mut timings: Vec<(&str, f64)> = Vec::new();
    let server_mode = args.server.is_some();
    if let Err(message) =
        drive_sequence(&driver, &args, &repo, &session_id, server_mode, &mut timings)
    {
        // report and still stop the runtime
        println!("ERROR: {message}");
        let _ = child.kill();
    }
    if server_mode {
        // dsh-rs serve ends on stdin close; the tolerated shutdown error
        // leaves the process running until here.
        driver.close_stdin();
    }

    let status = wait_child(&mut child, Duration::from_secs(30));
    drop(reader);
    join_reader(&driver, Duration::from_secs(5));
    timings.push(("total_ms", driver.stamp_ms()));

    // Summary: re-read the recording, exactly like the Python probe.
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut final_text: Vec<String> = Vec::new();
    if let Ok(file) = File::open(&args.out) {
        for line in BufReader::new(file).lines() {
            let line = match line {
                Ok(l) => l,
                Err(_) => continue,
            };
            if line.trim().is_empty() {
                continue;
            }
            let row = match serde_json::from_str::<Value>(&line) {
                Ok(row) => row,
                Err(_) => continue,
            };
            let dir = row.get("dir").and_then(Value::as_str).unwrap_or("");
            let frame = row.get("frame");
            let key = match frame {
                Some(Value::Object(obj)) => {
                    let method = match obj.get("method") {
                        Some(Value::String(m)) => m.clone(),
                        Some(other) => py_json(other),
                        None => "response".to_string(),
                    };
                    format!("{dir} {method}")
                }
                _ => format!("{dir} unparsed"),
            };
            *counts.entry(key).or_insert(0) += 1;
            if let Some(Value::Object(obj)) = frame {
                if obj.get("method").and_then(Value::as_str) == Some("session.event") {
                    if let Some(event) = obj.get("params").and_then(|p| p.get("event")) {
                        if event.get("type").and_then(Value::as_str) == Some("assistant/message") {
                            let data = event.get("data").cloned().unwrap_or(Value::Null);
                            let text = py_json(&data);
                            final_text.push(text.chars().take(300).collect());
                        }
                    }
                }
            }
        }
    }

    println!("session id: {session_id}");
    let exit_code = match status {
        Some(status) => status.code().unwrap_or(-1),
        None => -1,
    };
    println!("exit code: {exit_code}");
    let timings_json: Vec<String> = timings
        .iter()
        .map(|(k, v)| format!("\"{k}\": {}", py_float(round_to(*v, 10.0))))
        .collect();
    println!("timings (ms): {{{}}}", timings_json.join(", "));
    println!("frames by direction and method:");
    for (key, value) in &counts {
        println!("  {value:5}  {key}");
    }
    println!("assistant/message events (first 300 chars each):");
    for text in &final_text {
        println!("  {text}");
    }
    println!("frames: {}", args.out.display());
    let stderr_size = std::fs::metadata(&stderr_path).map(|m| m.len()).unwrap_or(0);
    println!("stderr: {} ({stderr_size} bytes)", stderr_path.display());

    if exit_code == 0 {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::file_uri;
    use std::path::Path;

    #[test]
    fn file_uri_matches_python_as_uri() {
        let cases = [
            ("/tmp/a:b@c d", "file:///tmp/a%3Ab%40c%20d"),
            ("/home/x/node_modules/tsx/dist/esm/index.mjs", "file:///home/x/node_modules/tsx/dist/esm/index.mjs"),
            ("/tmp/ñ", "file:///tmp/%C3%B1"),
            ("/tmp/a+b(c)!$=,;~_-.", "file:///tmp/a%2Bb%28c%29%21%24%3D%2C%3B~_-."),
        ];
        for (path, expected) in cases {
            assert_eq!(file_uri(Path::new(path)), expected, "path {path}");
        }
    }

    #[test]
    fn patch_with_default_base_url_is_unchanged() {
        assert_eq!(super::patch_text("http://127.0.0.1:8094/v1"), super::PATCH);
        let custom = super::patch_text("http://127.0.0.1:8095/v1");
        assert!(custom.contains("        baseURL: http://127.0.0.1:8095/v1\n"));
        assert_eq!(custom.matches("baseURL:").count(), 1);
    }

    #[test]
    fn patch_with_disable_rows_marks_rows_disabled() {
        let out = super::patch_text_with_disabled_rows("http://127.0.0.1:8095/v1", "tool-todo, tool-skill,tool-web");
        // The base rewrite is kept.
        assert!(out.contains("        baseURL: http://127.0.0.1:8095/v1\n"), "{out}");
        // One disable operation per row id, in the bundle-patch style.
        assert!(out.ends_with(
            "- id: tool-todo\n  disabled: true\n- id: tool-skill\n  disabled: true\n- id: tool-web\n  disabled: true\n"
        ), "{out}");
        // Without disable-rows the PATCH stays byte-identical: the disable
        // patch is the default patch plus exactly the appended operations.
        let base = super::patch_text("http://127.0.0.1:8095/v1");
        assert!(!base.contains("disabled"), "{base}");
        assert!(out.starts_with(&base), "{out}");
        assert_eq!(out.strip_prefix(&base).unwrap(),
            "- id: tool-todo\n  disabled: true\n- id: tool-skill\n  disabled: true\n- id: tool-web\n  disabled: true\n");
    }
}
