#!/usr/bin/env bash
# tools/e5_check.sh - the GPU check of the E5b bridge. Juan runs it under tools/gpu_check.sh:
#   tools/gpu_check.sh --max-minutes 15 e5b -- bash tools/e5_check.sh
# What it does: tools/e5_ref.py starts Basalt's own server once (--serve; one-shot refuses this model with
# --spec 0) and records what it generates for p500, p4k and p32k of scratch/e5/c1/reference/requests.jsonl
# (--max-new 128; greedy GEN requests, their "T <id>" lines are the output) into OUT/requests.jsonl, its
# stderr going to OUT/ref.err; then, once that engine is gone and no type-C process holds the card, it runs
# basalt-e5 once (stdin from /dev/null, E5_REQUESTS/E5_NAMES/E5_OUT in the environment) so Rust's
# e5_main drives the same three requests through the bridge into OUT/e5.jsonl; then it prints one line per
# name with equal/total, first_diff, prompt_ms and decode_ms. The last line is BRIDGE OK when every request
# has equal = total, else BRIDGE DIFFERS. A program that fails prints its stderr tail and the script ends 1.
# OUT is $GPU_CHECK_DIR when set (gpu_check.sh gives it), else scratch/e5/check of the repo.
# With one first argument "resume" it runs the E5d resume check instead: no reference and no wait, basalt-e5
# with E5_MODE=resume over p4k and p32k of the reference inputs (E5_REQUESTS=$REF), one line per name, and a
# last line of RESUME OK when every count is 128, the resumed positions are 0, K, L, L, the cancel finished with
# cancel, e_resumed_at equals cancel_live and e_eq_a is 128, else RESUME DIFFERS. cancel_live may be more than
# K: a cancel that lands after the read has ended keeps the whole read.
set -u
MODE=${1:-}

REPO=$(cd "$(dirname "$0")/.." && pwd)
OUT=${GPU_CHECK_DIR:-$REPO/scratch/e5/check}
BIN=$REPO/scratch/e5/basalt-011-src/bin
REF=$REPO/scratch/e5/c1/reference/requests.jsonl
NAMES="p500 p4k p32k"

# MODEL is the model the production server starts: the MODEL path of ~/bin/manifiestate_qwen4.
MODEL=$(sed -n 's|^MODEL=||p' "$HOME/bin/manifiestate_qwen4" | head -n1)
if [ -z "$MODEL" ]; then
  echo "e5_check: ~/bin/manifiestate_qwen4 carries no MODEL line" >&2
  exit 1
fi

mkdir -p "$OUT"

# The flags both programs take. One-shot basalt refuses this model with --spec 0; only --serve takes it,
# so the reference comes from basalt --serve (tools/e5_ref.py) and basalt-e5 runs with the same set.
COMMON=(--model "$MODEL" --kv int8 --max-context 40960 --gpu 0 --spec 0 --adapt-swaps 0
        --reproducible --prompt-cache 0 --max-running 1 --serve)

# The resume check of E5d: the reference is skipped (nothing to record, nothing to wait for) and basalt-e5
# alone runs with E5_MODE=resume over p4k and p32k of the reference inputs; then one line per name and the
# verdict on the last line: RESUME OK when every count is 128, the resumed positions are 0, K, L, L, the cancel
# finished with cancel, e_resumed_at equals cancel_live and e_eq_a is 128, else RESUME DIFFERS. cancel_live may
# be more than K: a cancel that lands after the read has ended keeps the whole read.
if [ "$MODE" = "resume" ]; then
  e5out=$OUT/e5.jsonl
  e5err=$OUT/e5.err
  E5_MODE=resume E5_REQUESTS="$REF" E5_NAMES="p4k,p32k" E5_OUT="$e5out" \
    "$BIN/basalt-e5" "${COMMON[@]}" </dev/null >"$OUT/e5.stdout" 2>"$e5err"
  code=$?
  if [ $code -ne 0 ]; then
    echo "e5_check: basalt-e5 failed (exit $code); its stderr tail:" >&2
    tail -n 20 "$e5err" >&2
    exit 1
  fi
  python3 - "$e5out" "$REF" p4k p32k <<'EOF'
import json, sys
path, ref, names = sys.argv[1], sys.argv[2], sys.argv[3:]
lengths = {}
with open(ref) as f:
    for line in f:
        line = line.strip()
        if line:
            value = json.loads(line)
            lengths[value["name"]] = len(value["input"])
by_name = {}
with open(path) as f:
    for line in f:
        line = line.strip()
        if line:
            value = json.loads(line)
            by_name[value["name"]] = value
ok = True
for name in names:
    value = by_name.get(name)
    if value is None:
        print(f"e5_check: {path} carries no line for {name}", file=sys.stderr)
        sys.exit(1)
    k = lengths.get(name, 0) // 2
    print(
        f"{name} b_eq_a={value['b_eq_a']} d_eq_c={value['d_eq_c']} resumed_at={value['resumed_at']} "
        f"prompt_ms={value['prompt_ms']} snapshot_at={value['snapshot_at']} snapshot_bytes={value['snapshot_bytes']} "
        f"cancel_finish={value['cancel_finish']} cancel_ms={value['cancel_ms']} cancel_live={value['cancel_live']} "
        f"e_resumed_at={value['e_resumed_at']} e_eq_a={value['e_eq_a']}"
    )
    resumed = value["resumed_at"]
    if (value["b_eq_a"] != 128 or value["d_eq_c"] != 128
            or resumed != [0, k, value["snapshot_at"], value["snapshot_at"]]
            or value["cancel_finish"] != "cancel"
            or value["e_resumed_at"] != value["cancel_live"]
            or value["e_eq_a"] != 128):
        ok = False
print("RESUME OK" if ok else "RESUME DIFFERS")
EOF
  exit $?
fi

# a. The reference: one call to tools/e5_ref.py loads the engine once and records what Basalt --serve
# generates for every name (greedy GEN, --max-new 128) into OUT/requests.jsonl; its stderr goes to
# OUT/ref.err. On failure e5_ref.py prints the reason and the ref.err tail and exits 1.
REQ=$OUT/requests.jsonl
python3 "$REPO/tools/e5_ref.py" --bin "$BIN/basalt" --ref "$REF" --names "$NAMES" --out "$OUT" \
  --max-new 128 -- "${COMMON[@]}"
code=$?
if [ $code -ne 0 ]; then
  echo "e5_check: the reference run failed (exit $code)" >&2
  exit 1
fi

# The rule of a free card: tools/gpu_compute.sh (compute_procs/compute_holders, type C only; the desktop
# processes are type G or C+G and do not count).
. "$REPO/tools/gpu_compute.sh"

# a2. Before basalt-e5 loads: the reference engine is gone and no type-C process holds the card; at most 60s.
end=$((SECONDS + 60))
while :; do
  holders=$(compute_holders 0)
  free=no
  # nvidia-smi itself cannot answer (command fails or empty output): not free, keep waiting.
  out=$(nvidia-smi -i 0 -q -d PIDS 2>/dev/null) && [ -n "$out" ] && [ -z "$holders" ] && free=yes
  if [ "$free" = yes ] && ! pgrep -f "$BIN/basalt " >/dev/null 2>&1; then
    break
  fi
  if [ "$SECONDS" -ge "$end" ]; then
    echo "e5_check: 60s after the reference engine the card is still held by ${holders:-unknown}; basalt-e5 not started" >&2
    exit 1
  fi
  sleep 1
done

# b. basalt-e5 once: the COMMON --serve drives the three requests through the bridge; e5_main writes
# OUT/e5.jsonl.
e5out=$OUT/e5.jsonl
e5err=$OUT/e5.err
E5_REQUESTS="$REQ" E5_NAMES="p500,p4k,p32k" E5_OUT="$e5out" \
  "$BIN/basalt-e5" "${COMMON[@]}" </dev/null >"$OUT/e5.stdout" 2>"$e5err"
code=$?
if [ $code -ne 0 ]; then
  echo "e5_check: basalt-e5 failed (exit $code); its stderr tail:" >&2
  tail -n 20 "$e5err" >&2
  exit 1
fi

# c. One line per name, then the verdict: BRIDGE OK when every request has equal = total.
python3 - "$e5out" $NAMES <<'EOF'
import json, sys
path, names = sys.argv[1], sys.argv[2:]
by_name = {}
with open(path) as f:
    for line in f:
        line = line.strip()
        if line:
            value = json.loads(line)
            by_name[value["name"]] = value
ok = True
for name in names:
    value = by_name.get(name)
    if value is None:
        print(f"e5_check: {path} carries no line for {name}", file=sys.stderr)
        sys.exit(1)
    first_diff = "null" if value["first_diff"] is None else str(value["first_diff"])
    print(
        f"{name} equal={value['equal']}/{value['total']} first_diff={first_diff} "
        f"prompt_ms={value['prompt_ms']} decode_ms={value['decode_ms']}"
    )
    if value["equal"] != value["total"]:
        ok = False
print("BRIDGE OK" if ok else "BRIDGE DIFFERS")
EOF
exit $?