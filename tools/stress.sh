#!/usr/bin/env bash
# Runs one integration test binary many times under CPU load, to expose races.
# Usage: tools/stress.sh [--ignored] <crate> <test file> [runs=100] [test name]
# --ignored passes --ignored to the test binary, so #[ignore] tests run too.
set -euo pipefail
ignored=0
positional=()
for arg in "$@"; do
  if [ "$arg" = "--ignored" ]; then ignored=1; else positional+=("$arg"); fi
done
[ ${#positional[@]} -ge 2 ] || {
  echo "usage: tools/stress.sh [--ignored] <crate> <test file> [runs=100] [test name]" >&2
  exit 2
}
crate=${positional[0]}; file=${positional[1]}; runs=${positional[2]:-100}; name=${positional[3]:-}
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
args=(); [ "$ignored" -eq 1 ] && args+=(--ignored)
load=(); for _ in $(seq "$(nproc)"); do (while :; do :; done) & load+=($!); done
trap 'kill "${load[@]}" 2>/dev/null || true' EXIT
cd "crates/$crate"   # cargo runs tests from the crate's folder
mkdir -p ../../target/stress; log=../../target/stress/$file.log; : >"$log"
bad=0
for i in $(seq "$runs"); do
  if ! out=$(timeout 60 "$bin" ${name:+"$name"} ${args[@]+"${args[@]}"} 2>&1); then bad=$((bad+1)); printf '== run %s\n%s\n' "$i" "$out" >>"$log"; continue; fi
  # A run that executes no test passes silently: the filter matched nothing
  # (#[ignore] tests without --ignored, a typo'd name). Fail loudly instead.
  if ! grep -q '^running [1-9]' <<<"$out"; then
    printf '== run %s (0 tests)\n%s\n' "$i" "$out" >>"$log"
    echo "stress: run $i executed 0 tests: filter \"${name:-<none>}\" matched nothing; ignored tests need --ignored" >&2
    echo "details: target/stress/$file.log" >&2
    exit 1
  fi
done
echo "$((runs-bad))/$runs runs passed"
[ "$bad" -eq 0 ] || { grep -E '^test .*FAILED' "$log" | sort | uniq -c; echo "details: target/stress/$file.log"; exit 1; }
