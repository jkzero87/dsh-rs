#!/usr/bin/env bash
# tools/e5_check.sh - the GPU check of the E5b bridge. Juan runs it under tools/gpu_check.sh:
#   tools/gpu_check.sh --max-minutes 15 e5b -- bash tools/e5_check.sh
# What it does: for p500, p4k and p32k of scratch/e5/c1/reference/requests.jsonl it records what Basalt alone
# generates (--max-new 128; its "T <id>" lines are the output) into OUT/requests.jsonl; then it runs
# basalt-e5 once (--serve, stdin from /dev/null, E5_REQUESTS/E5_NAMES/E5_OUT in the environment) so Rust's
# e5_main drives the same three requests through the bridge into OUT/e5.jsonl; then it prints one line per
# name with equal/total, first_diff, prompt_ms and decode_ms. The last line is BRIDGE OK when every request
# has equal = total, else BRIDGE DIFFERS. A program that fails prints its stderr tail and the script ends 1.
# OUT is $GPU_CHECK_DIR when set (gpu_check.sh gives it), else scratch/e5/check of the repo.
set -u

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

# The flags both programs take.
COMMON=(--model "$MODEL" --kv int8 --max-context 40960 --gpu 0 --spec 0 --adapt-swaps 0)

# a. One name: the reference's input ids to OUT/NAME.ids, then Basalt alone generates up to 128 tokens; the
# "T <id>" lines are the output; requests.jsonl carries name, input and that output.
REQ=$OUT/requests.jsonl
: >"$REQ"
for name in $NAMES; do
  ids=$OUT/$name.ids
  python3 -c '
import json, sys
ref, name, out = sys.argv[1:4]
with open(ref) as f:
    for line in f:
        line = line.strip()
        if line and json.loads(line).get("name") == name:
            with open(out, "w") as w:
                w.write("\n".join(str(t) for t in json.loads(line)["input"]) + "\n")
            break
    else:
        sys.exit(1)
' "$REF" "$name" "$ids"
  if [ $? -ne 0 ]; then
    echo "e5_check: $REF carries no request $name" >&2
    exit 1
  fi
  gen=$OUT/$name.gen
  generr=$OUT/$name.gen.err
  "$BIN/basalt" "${COMMON[@]}" --tokens-file "$ids" --max-new 128 >"$gen" 2>"$generr"
  code=$?
  if [ $code -ne 0 ]; then
    echo "e5_check: basalt failed on $name (exit $code); its stderr tail:" >&2
    tail -n 20 "$generr" >&2
    exit 1
  fi
  python3 -c '
import json, sys
ref, name, gen, req = sys.argv[1:5]
with open(ref) as f:
    for line in f:
        line = line.strip()
        if line and json.loads(line).get("name") == name:
            inp = json.loads(line)["input"]
            break
    else:
        sys.exit(1)
out = []
with open(gen) as f:
    for line in f:
        parts = line.split()
        if len(parts) == 2 and parts[0] == "T":
            out.append(int(parts[1]))
with open(req, "a") as w:
    w.write(json.dumps({"name": name, "input": inp, "output": out}) + "\n")
sys.exit(0 if out else 1)
' "$REF" "$name" "$gen" "$REQ"
  if [ $? -ne 0 ]; then
    echo "e5_check: basalt carried no T line for $name" >&2
    exit 1
  fi
done

# b. basalt-e5 once: --serve drives the three requests through the bridge; e5_main writes OUT/e5.jsonl.
e5out=$OUT/e5.jsonl
e5err=$OUT/e5.err
E5_REQUESTS="$REQ" E5_NAMES="p500,p4k,p32k" E5_OUT="$e5out" \
  "$BIN/basalt-e5" "${COMMON[@]}" --serve </dev/null >"$OUT/e5.stdout" 2>"$e5err"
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