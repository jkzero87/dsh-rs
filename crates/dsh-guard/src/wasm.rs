//! The wasm32 C ABI of the judge (dsh-rs piece 3b).
//!
//! This module is compiled only for `target_arch = "wasm32"` (see lib.rs), so
//! the host crate keeps its pure-Rust API and `cargo test` is unaffected. It
//! exposes three plain C functions the plugin's JS loader
//! (`dsh-auto-approve/lib/wasm-judge.js`) calls without wasm-bindgen:
//!
//! - `dsh_guard_alloc(len) -> ptr` — allocate `len bytes from the module's
//!   heap; the JS side writes the request JSON there.
//! - `dsh_guard_dealloc(ptr, len)` — return a block from [`dsh_guard_alloc`].
//! - `dsh_guard_judge(ptr, len) -> u64` — judge one request. Returns
//!   `(ptr << 32) | len` of a UTF-8 JSON verdict; `0` means the request could
//!   not be judged and the loader must fall back to the JS judge.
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