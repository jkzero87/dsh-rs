#!/usr/bin/env bash
# Runs one integration test binary many times under CPU load, to expose races.
# Usage: tools/stress.sh <crate> <test file> [runs=100] [test name]
set -euo pipefail
crate=$1; file=$2; runs=${3:-100}; name=${4:-}
cd "$(dirname "$0")/.."
bin=$(cargo test --release -p "$crate" --test "$file" --no-run --message-format=json 2>/dev/null |
  python3 -c 'import json,sys
t=sys.argv[1]; out=""
for l in sys.stdin:
    try: m=json.loads(l)
    except ValueError: continue
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]==t and "test" in m["target"]["kind"]: out=m["executable"]
print(out)' "$file")
[ -n "$bin" ] || { echo "build failed: run cargo test --release -p $crate --test $file --no-run"; exit 2; }
load=(); for _ in $(seq "$(nproc)"); do (while :; do :; done) & load+=($!); done
trap 'kill "${load[@]}" 2>/dev/null || true' EXIT
cd "crates/$crate"   # cargo runs tests from the crate's folder
mkdir -p ../../target/stress; log=../../target/stress/$file.log; : >"$log"
bad=0
for i in $(seq "$runs"); do
  if ! out=$(timeout 60 "$bin" ${name:+"$name"} 2>&1); then bad=$((bad+1)); printf '== run %s\n%s\n' "$i" "$out" >>"$log"; fi
done
echo "$((runs-bad))/$runs runs passed"
[ "$bad" -eq 0 ] || { grep -E '^test .*FAILED' "$log" | sort | uniq -c; echo "details: target/stress/$file.log"; exit 1; }