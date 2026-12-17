//! The wasm32 C ABI of the judge (dsh-rs piece 3b).
//!
//! This module is compiled only for `target_arch = "wasm32"` (see lib.rs), so
//! the host crate keeps its pure-Rust API and `cargo test` is unaffected. It
//! exposes plain C functions the plugin's JS loader
//! (`dsh-auto-approve/lib/wasm-judge.js`) calls without wasm-bindgen:
//!
//! - `dsh_guard_alloc(len) -> ptr` — allocate `len bytes from the module's
//!   heap; the JS side writes the request JSON there.
//! - `dsh_guard_dealloc(ptr, len)` — return a block from [`dsh_guard_alloc`].
//! - `dsh_guard_judge(ptr, len) -> u64` — judge one request. Returns
//!   `(ptr << 32) | len` of a UTF-8 JSON verdict; `0` means the request could
//!   not be judged and the loader must fall back to the JS judge.
//!
//! Piece 3d adds the thin boundary around the Rust-shaped fast judge (see the
//! "fast-judge ABI" section below): `dsh_guard_judge_fast_raw(...)` takes the
//! five request strings as raw pointers into a JS-owned scratch buffer and
//! returns one u32 verdict, and `dsh_guard_rule_names()` hands the rule-name
//! table to the loader once. The loader is
//! `dsh-auto-approve/lib/wasm-fast-judge.js`.
//!
//! Memory: the module uses the stock `wasm32-unknown-unknown` global allocator
//! (dlmalloc) — no custom heap. `alloc`/`dealloc` hand out and take back plain
//! `Vec<u8>` buffers, and the judge serializes its verdict into a `Vec<u8>`
//! shrunk to fit, so every block JS receives has `capacity == len` and can be
//! returned with `dealloc(ptr, len)`. The JS loader MUST call `dealloc` on both
//! the input and the output buffer after copying; blocks it never frees are
//! reclaimed by dlmalloc's reuse, and linear memory stays bounded.
//!
//! Request JSON — everything the JS judge needs is passed IN; the module reads
//! no environment and touches no filesystem:
//!
//! ```json
//! {
//!   "toolName": "bash",
//!   "arguments": { "command": "ls" },
//!   "reason": "escalate sandbox to danger-full-access: ...",
//!   "sessionCwd": "/home/jkzero/proj",
//!   "homeDir": "/home/jkzero"
//! }
//! ```
//!
//! `arguments` absent or `null` is the JS `undefined` (unresolvable);
//! `reason` and `sessionCwd` are optional; `homeDir` is required (the JS
//! listener passes `homedir()`). The escalation mode is parsed here with
//! [`crate::escalation_mode`], exactly as the difftest oracle does.
//!
//! Verdict JSON — the same shape `decideRequest` returns (lib/index.js:60):
//! `{"outcome": "allowed-once" | "no-decision", "rule": "...", "target": "..."}`.
//! The one documented divergence of the Rust port stays: literal `null`
//! arguments read as unresolvable (`defer.arguments-unresolvable`) instead of
//! throwing (lib.rs module doc).

use serde_json::Value;

use crate::{Request, escalation_mode, judge, target_paths_of};

// ---------------------------------------------------------------------------
// C ABI exports.
// ---------------------------------------------------------------------------

/// Allocate `len bytes from the module's heap for the JS side to write a
/// request into. The returned block has `capacity == len`, so the JS side
/// returns it with [`dsh_guard_dealloc`] using the same `len`.
#[unsafe(no_mangle)]
pub extern "C" fn dsh_guard_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Free a block from [`dsh_guard_alloc`].
///
/// # Safety
/// `block`/`len` must be a pair returned by [`dsh_guard_alloc`] (the block was
/// created with `capacity == len` and has not been freed or mutated otherwise).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dsh_guard_dealloc(block: *mut u8, len: usize) {
    // SAFETY: the caller contract guarantees block/len came from dsh_guard_alloc,
    // so this reconstructs the exact Vec that was forgotten and drops it.
    unsafe { drop(Vec::<u8>::from_raw_parts(block, 0, len)) }
}

/// Judge one request and return `(ptr << 32) | len` of the UTF-8 JSON
/// verdict (module doc for the shapes), or `0` when the request is malformed,
/// `homeDir` is missing, or the verdict cannot be serialized — in every such
/// case the JS loader falls back to the JS judge.
///
/// The returned block has `capacity == len` (the verdict `Vec` is shrunk to
/// fit before being handed out); the JS loader must return it with
/// [`dsh_guard_dealloc`] after copying.
///
/// # Safety
/// `input` must point to `len` readable bytes (a block from
/// [`dsh_guard_alloc`]).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dsh_guard_judge(input: *const u8, len: usize) -> u64 {
    let request: Value = match serde_json::from_slice(unsafe {
        std::slice::from_raw_parts(input, len)
    }) {
        Ok(value) => value,
        Err(_) => return 0,
    };
    // homeDir is required: every path rule is judged against it (JS: homedir()).
    let home = match request.get("homeDir").and_then(Value::as_str) {
        Some(home) if !home.is_empty() => home,
        _ => return 0,
    };
    // index.js:61 — a non-string toolName reads as "unknown".
    let tool_name = request
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    // Absent or null arguments = the JS `undefined` (unresolvable).
    let arguments = request.get("arguments").cloned().unwrap_or(Value::Null);
    let escalation = escalation_mode(request.get("reason").and_then(Value::as_str));

    // The logged target, rebuilt exactly like index.js:63-66: the tool's
    // paths joined with " + ", else the command string, else "".
    let unresolvable = arguments.is_null();
    let paths = if unresolvable {
        None
    } else {
        target_paths_of(tool_name, &arguments)
    };
    let command = if unresolvable {
        None
    } else {
        arguments.get("command").and_then(Value::as_str)
    };
    let target = match paths {
        Some(paths) => paths.join(" + "),
        None => command.unwrap_or("").to_string(),
    };

    let verdict = judge(&Request {
        tool_name: tool_name.to_string(),
        arguments,
        escalation,
        session_cwd: request
            .get("sessionCwd")
            .and_then(Value::as_str)
            .map(str::to_string),
        home_dir: home.to_string(),
    });

    let response = serde_json::json!({
        "outcome": verdict.decision(),
        "rule": verdict.rule(),
        "target": target,
    });
    let mut bytes = match serde_json::to_vec(&response) {
        Ok(bytes) => bytes,
        Err(_) => return 0,
    };
    // Hand out a block with capacity == len so JS can return it with
    // dealloc(ptr, len) (see module doc).
    bytes.shrink_to_fit();
    let len = bytes.len();
    let out = bytes.as_ptr();
    std::mem::forget(bytes);
    ((out as u64) << 32) | len as u64
}

// ---------------------------------------------------------------------------
// The fast-judge ABI (dsh-rs piece 3d): same module, next to the 3b exports.
//
// The 3b boundary paid JSON encode/decode + alloc/dealloc on every call, which
// cost more than the Rust judge saved (3b verdict: KEEP JS). `judge_fast_raw`
// is the thin boundary around the Rust-shaped judge (`crate::fast::judge_fast`):
// the five input strings (tool, raw arguments text, reason, session cwd, home)
// are passed as raw pointers into ONE scratch buffer the JS side owns (it
// allocates it once with `dsh_guard_alloc` and grows it only when too small),
// and the verdict comes back as one u32 — no JSON on either side, no per-call
// alloc/dealloc.
// ---------------------------------------------------------------------------

/// The error sentinel of [`dsh_guard_judge_fast_raw`]: no RuleId or allow bit
/// combination equals it (ids are 0..=27, the allow bit is bit 16). JS treats
/// it as a runtime error and falls back to the JS judge with one log line.
pub const JUDGE_FAST_ERROR: u32 = 0xffff_ffff;

/// The rule-name table ([`crate::fast::RULE_NAMES`], host-tested against
/// `RuleId::as_str`) as one NUL-separated blob, joined once on first use and
/// never moved or freed, so the pointer handed to JS stays valid for the
/// lifetime of the instance.
static RULE_NAMES_BLOB: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| crate::fast::RULE_NAMES.join("\0"));

/// The rule names the JS loader needs to map a verdict's u16 rule id back to
/// the logged rule string: the 28 names of [`crate::fast::RULE_NAMES`] in
/// discriminant order, joined with NUL. Returns `(ptr << 32) | len` (a u64,
/// BigInt in JS) of the UTF-8 blob inside the module's linear memory. The
/// blob is module-owned static data: JS reads it once at load and never frees
/// it.
#[unsafe(no_mangle)]
pub extern "C" fn dsh_guard_rule_names() -> u64 {
    let blob = RULE_NAMES_BLOB.as_bytes();
    ((blob.as_ptr() as u64) << 32) | blob.len() as u64
}

/// Read one input string from linear memory. `None` when the JS side passed no
/// string for the field (len 0) or a null pointer; `None` also on invalid
/// UTF-8, which the JS side never produces (TextEncoder) — the caller treats
/// every `None` uniformly.
///
/// # Safety
/// `ptr`/`len` must point to `len` readable bytes of the module's linear
/// memory (the JS scratch buffer), or be (null, 0).
unsafe fn read_input(ptr: *const u8, len: usize) -> Option<&'static str> {
    if len == 0 || ptr.is_null() {
        return None;
    }
    // SAFETY: the caller contract guarantees the block is readable module
    // memory for `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok()
}

/// Read a required input string: `None` only on a null pointer or invalid
/// UTF-8. An empty string reads as `Some("")` (the JS side passes "" for a
/// field that exists but is empty, e.g. an empty tool name).
///
/// # Safety
/// same contract as [`read_input`].
unsafe fn read_required(ptr: *const u8, len: usize) -> Option<&'static str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller contract guarantees the block is readable module
    // memory for `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).ok()
}

/// Judge one request with the Rust-shaped fast judge (piece 3c) and return one
/// u32: bits 0..16 the [`crate::fast::RuleId`] discriminant of the logged rule,
/// bit 16 the allow flag (1 = `allowed-once`, 0 = `no-decision`), mirroring
/// [`crate::fast::RuleId::is_allow`]. JS maps the id to the rule string with
/// [`dsh_guard_rule_names`].
///
/// The five inputs are raw strings already on the JS side, written into the
/// JS-owned scratch buffer (no JSON, no per-call alloc):
/// - `tool` — the tool name (required; "" judges as an unknown tool, like the
///   JS judge's `unknown` fallback never firing for a real empty name)
/// - `args` — the tool call's arguments EXACTLY as logged (the raw `tool/call`
///   `arguments` JSON text from the session log, not re-serialized); the fast
///   judge scans it itself. Absent/unresolvable = len 0.
/// - `reason` — the approval reason (escalation asks are parsed here). Absent = len 0.
/// - `cwd` — the session working directory. Absent = len 0.
/// - `home` — $HOME, required and non-empty (every path rule is judged
///   against it, like the 3b ABI's `homeDir`).
///
/// Returns [`JUDGE_FAST_ERROR`] when an input is missing/invalid UTF-8 or
/// `home` is empty — the JS loader falls back to the JS judge with one log
/// line. A panic inside the judge aborts the instance (panic=abort), which
/// surfaces to JS as a throwing call — also a fallback trigger.
///
/// # Safety
/// every `ptr`/`len` pair must point to `len` readable bytes of the module's
/// linear memory (the JS scratch buffer), or be (null, 0) for an absent field.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dsh_guard_judge_fast_raw(
    tool_ptr: *const u8,
    tool_len: usize,
    args_ptr: *const u8,
    args_len: usize,
    reason_ptr: *const u8,
    reason_len: usize,
    cwd_ptr: *const u8,
    cwd_len: usize,
    home_ptr: *const u8,
    home_len: usize,
) -> u32 {
    // SAFETY: the caller contract guarantees every pair is a readable block of
    // the module's linear memory or (null, 0).
    let Some(tool) = (unsafe { read_required(tool_ptr, tool_len) }) else {
        return JUDGE_FAST_ERROR;
    };
    let Some(home) = (unsafe { read_required(home_ptr, home_len) }) else {
        return JUDGE_FAST_ERROR;
    };
    if home.is_empty() {
        return JUDGE_FAST_ERROR;
    }
    let args = unsafe { read_input(args_ptr, args_len) };
    let reason = unsafe { read_input(reason_ptr, reason_len) };
    let cwd = unsafe { read_input(cwd_ptr, cwd_len) };
    let verdict = crate::fast::judge_fast(tool, args, reason, cwd, home);
    let rule = u32::from(verdict.rule as u16);
    let allow = u32::from(verdict.rule.is_allow()) << 16;
    rule | allow
}