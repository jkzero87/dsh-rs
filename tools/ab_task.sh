#!/usr/bin/env bash
# tools/ab_task.sh — piece 8 step 10: A/B of one real task, dsh vs dsh-rs, 3 runs each.
#
# One script, no framework. Runs strictly one agent at a time, interleaved:
# dsh-1, rs-1, rs-2, dsh-2, dsh-3, rs-3. 8-minute timeout per run; a timeout
# is a failed run and is never rerun. Launch this ONCE, in the background,
# with wider sandbox access (dsh-rs's tools need the systemd user bus).
# Do not do other work meanwhile: the model server is shared with the runs.
#
# Outputs, all under scratch/ab/: clones dsh-1..3 rs-1..3, warm-up dirs, and
# runs/<label>/{stdout.txt,stderr.txt,time.txt,exit.txt,check.txt,test.txt,
# clippy.txt,gitdiff.txt,gitstatus.txt} plus events per run (dsh: events.jsonl
# frames + events.stderr.txt; dsh-rs: events.txt = its per-step stderr lines).
# The decision rule is in RESULTS.md, fixed before this script runs.
set -u

REPO=/home/jkzero/dsh-rs
AB="$REPO/scratch/ab"
TASK_FILE="$REPO/tools/ab_task.txt"
DRIVER_RS="$REPO/target/release/dsh-rs"
DRIVER_DSH="$REPO/target/release/dsh-drive"
RUN_TIMEOUT=480          # seconds per run; 8 minutes
DSH_WAIT_TIMEOUT=420     # dsh-drive's own session/wait limit, inside the 8-minute cap
CHECK_TIMEOUT=600        # seconds per post-run check command
LOG="$AB/run.log"

log() { printf '%s %s\n' "$(date '+%F %T')" "$*" | tee -a "$LOG"; }
fail() { log "FATAL: $*"; exit 1; }

# --- 0. sanity ---------------------------------------------------------------
[ -f "$TASK_FILE" ] || fail "missing $TASK_FILE"
[ -x /usr/bin/time ] || fail "missing /usr/bin/time"
command -v cargo >/dev/null 2>&1 || fail "cargo not on PATH"
command -v zstdcat >/dev/null 2>&1 || fail "zstdcat not on PATH (session logs are zstd)"
[ "$(git -C "$REPO" rev-parse --abbrev-ref HEAD)" = main ] || fail "main repo is not on main"
curl -s -m 5 http://127.0.0.1:8094/v1/models >/dev/null 2>&1 \
  || log "WARN: Basalt did not answer on 127.0.0.1:8094 (a run may fail)"
TASK="$(cat "$TASK_FILE")"
[ -n "$TASK" ] || fail "$TASK_FILE is empty"

# --- 1. six clones from the same commit --------------------------------------
if [ -e "$AB/dsh-1" ] || [ -e "$AB/rs-1" ] || [ -d "$AB/runs" ]; then
  fail "$AB already has clones or runs; a run is never rerun — delete $AB by hand to start a new round"
fi
COMMIT=$(git -C "$REPO" rev-parse HEAD)
log "commit under test: $COMMIT"
# scratch/ must be git-ignored: clones and their run artifacts stay out of git status
git -C "$REPO" check-ignore -q scratch/ab/probe || fail "scratch/ab is not git-ignored in $REPO"
for n in 1 2 3; do
  for side in dsh rs; do
    git clone --quiet "$REPO" "$AB/$side-$n" || fail "clone $side-$n"
    got=$(git -C "$AB/$side-$n" rev-parse HEAD)
    [ "$got" = "$COMMIT" ] || fail "$side-$n is at $got, expected $COMMIT"
    git -C "$AB/$side-$n" check-ignore -q scratch/ab/probe || fail "$side-$n: scratch/ab not git-ignored"
  done
done
log "6 clones ready at $COMMIT"

# --- 2. the two drivers, built once from the main repo ------------------------
log "building drivers (release, once)"
cargo build --release --quiet --manifest-path "$REPO/Cargo.toml" -p dsh-agent --bin dsh-rs \
  || fail "build dsh-rs"
cargo build --release --quiet --manifest-path "$REPO/Cargo.toml" -p dsh-driver --bin dsh-drive \
  || fail "build dsh-drive"
[ -x "$DRIVER_RS" ] && [ -x "$DRIVER_DSH" ] || fail "driver binaries missing"
log "drivers ready"

# --- 3. prebuild each clone (untimed; the runs and checks must not build deps) --
log "prebuild: cargo test -p dsh-agent --no-run in each clone (parallel)"
pids=""
for n in 1 2 3; do
  for side in dsh rs; do
    clone="$AB/$side-$n"
    ( cd "$clone" && cargo test -p dsh-agent --no-run ) >"$AB/prebuild-$side-$n.log" 2>&1 &
    pids="$pids $!"
  done
done
for pid in $pids; do
  wait "$pid" || fail "a clone prebuild failed; see scratch/ab/prebuild-*.log"
done
log "prebuild done"

# --- 4. warm-up: one untimed short call per side ------------------------------
mkdir -p "$AB/warmup-dsh" "$AB/warmup-rs"
log "warm-up: dsh side (short prompt, no tools)"
( cd "$AB/warmup-dsh" && "$DRIVER_DSH" --effort low --timeout 120 \
    --out "$AB/warmup-dsh/frames.jsonl" \
    --prompt "Reply with exactly one word: ok. Do not call any tool." \
    >"$AB/warmup-dsh/stdout.txt" 2>"$AB/warmup-dsh/stderr.txt" ) \
  || log "WARN: dsh warm-up exited nonzero (see warmup-dsh/)"
log "warm-up: dsh-rs side (short prompt, no tools)"
"$DRIVER_RS" exec --cwd "$AB/warmup-rs" --effort low \
  "Reply with exactly one word: ok. Do not call any tool." \
  >"$AB/warmup-rs/stdout.txt" 2>"$AB/warmup-rs/stderr.txt" \
  || log "WARN: dsh-rs warm-up exited nonzero (see warmup-rs/)"
log "warm-ups done"

# --- helpers ------------------------------------------------------------------

# Run one agent in one clone, wrapped in /usr/bin/time -v and timeout.
# $1 = clone dir, $2 = run label, $3 = side (dsh|rs)
run_one() {
  local clone="$1" label="$2" side="$3"
  local dir="$AB/runs/$label"
  mkdir -p "$dir"
  log "$label: start ($side in $clone)"
  local rc
  if [ "$side" = dsh ]; then
    ( cd "$clone" && /usr/bin/time -v -o "$dir/time.txt" \
        timeout -k 10 "$RUN_TIMEOUT" \
        "$DRIVER_DSH" --effort low --timeout "$DSH_WAIT_TIMEOUT" \
          --out "$dir/events.jsonl" \
          --prompt "$TASK" \
          >"$dir/stdout.txt" 2>"$dir/stderr.txt" )
    rc=$?
  else
    ( cd "$clone" && /usr/bin/time -v -o "$dir/time.txt" \
        timeout -k 10 "$RUN_TIMEOUT" \
        "$DRIVER_RS" exec --cwd "$clone" --effort low "$TASK" \
          >"$dir/stdout.txt" 2>"$dir/stderr.txt" )
    rc=$?
    # dsh-rs has no separate event stream: its events are the per-step stderr lines
    cp "$dir/stderr.txt" "$dir/events.txt"
  fi
  echo "$rc" >"$dir/exit.txt"
  if [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; then
    log "$label: TIMEOUT after ${RUN_TIMEOUT}s — failed run, never rerun"
  else
    log "$label: done, driver exit $rc"
  fi
}

# Post-run checks, outside the timing. $1 = clone, $2 = label, $3 = side.
check_one() {
  local clone="$1" label="$2" side="$3"
  local dir="$AB/runs/$label"
  local test_rc clippy_rc changed
  {
    echo "== checks for $label (outside the timing) =="
    ( cd "$clone" && timeout "$CHECK_TIMEOUT" cargo test -p dsh-agent ) >"$dir/test.txt" 2>&1
    test_rc=$?
    echo "cargo test -p dsh-agent: $( [ "$test_rc" -eq 0 ] && echo PASS || echo FAIL ) (exit $test_rc); output in test.txt"
    ( cd "$clone" && timeout "$CHECK_TIMEOUT" cargo clippy -p dsh-agent --all-targets -- -D warnings ) >"$dir/clippy.txt" 2>&1
    clippy_rc=$?
    echo "cargo clippy -p dsh-agent --all-targets -- -D warnings: $( [ "$clippy_rc" -eq 0 ] && echo PASS || echo FAIL ) (exit $clippy_rc); output in clippy.txt"
    git -C "$clone" diff --stat >"$dir/gitdiff.txt" 2>&1
    git -C "$clone" status --porcelain >"$dir/gitstatus.txt" 2>&1
    if [ -s "$dir/gitdiff.txt" ] || [ -s "$dir/gitstatus.txt" ]; then changed=YES; else changed=NO; fi
    echo "changes in clone: $changed (git diff --stat in gitdiff.txt; git status --porcelain in gitstatus.txt)"
    if [ "$side" = rs ]; then
      echo "summary line: $(grep '^summary:' "$dir/stderr.txt" || echo MISSING)"
    else
      # Method histogram of the recorded frames: an approval or question frame
      # would mean the harness is broken (dsh-drive rejects both).
      echo "frame method histogram:"
      grep -o '"method": "[^"]*"' "$dir/events.jsonl" 2>/dev/null | sort | uniq -c | sed 's/^/  /' || echo "  (no frames)"
      # Model and effort actually used, from the run's own session logs.
      session_logs=$(find "$clone/scratch/sdk-home/sessions" -name 'session.v4.jsonl.zstd' 2>/dev/null | sort)
      if [ -z "$session_logs" ]; then
        echo "session evidence: NO SESSION LOG"
      else
        printf '%s\n' "$session_logs" | while read -r f; do zstdcat "$f"; done \
          | python3 -c '
import json, sys
steps = 0; model_ms = 0.0; prompt = 0; completion = 0; cfg = None
step_start_ms = None
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    r = json.loads(line)
    t = r["type"]
    if t == "request/header" and cfg is None:
        cfg = r["data"]["header"].get("config")
    elif t == "step/start":
        steps += 1
        step_start_ms = r.get("time")
    elif t == "assistant/message":
        d = r["data"]
        times = [e["time"] for e in (d.get("stream") or [])
                 if isinstance(e, dict) and isinstance(e.get("time"), (int, float))]
        if times and step_start_ms:
            model_ms += max(times) - step_start_ms
        u = d.get("usage") or {}
        prompt += u.get("inputTokens", 0) + u.get("cacheReadTokens", 0)
        completion += u.get("outputTokens", 0)
print("session evidence:", json.dumps({
    "config": cfg, "steps": steps, "model_ms": round(model_ms, 1),
    "prompt_tokens": prompt, "completion_tokens": completion}))
' 2>&1 || echo "session evidence: PARSE ERROR"
      fi
    fi
    if [ "$test_rc" -eq 0 ] && [ "$clippy_rc" -eq 0 ] && [ "$changed" = YES ]; then
      echo "SUCCESS: YES"
    else
      echo "SUCCESS: NO"
    fi
  } >"$dir/check.txt" 2>&1
  log "$label: checked — $(grep '^SUCCESS:' "$dir/check.txt") $(grep '^summary:\|^session evidence:' "$dir/check.txt" | head -1 | cut -c1-120)"
}

# --- 5. the runs: strictly one at a time, interleaved -------------------------
mkdir -p "$AB/runs"
run_one "$AB/dsh-1" dsh-1 dsh; check_one "$AB/dsh-1" dsh-1 dsh; sleep 10
run_one "$AB/rs-1"  rs-1  rs;  check_one "$AB/rs-1"  rs-1  rs;  sleep 10
run_one "$AB/rs-2"  rs-2  rs;  check_one "$AB/rs-2"  rs-2  rs;  sleep 10
run_one "$AB/dsh-2" dsh-2 dsh; check_one "$AB/dsh-2" dsh-2 dsh; sleep 10
run_one "$AB/dsh-3" dsh-3 dsh; check_one "$AB/dsh-3" dsh-3 dsh; sleep 10
run_one "$AB/rs-3"  rs-3  rs;  check_one "$AB/rs-3"  rs-3  rs

log "all 6 runs done; results go to RESULTS.md by hand"
