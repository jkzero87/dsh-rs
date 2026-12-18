#!/usr/bin/env python3
"""exec_probe.py — run the same probes through dsh's own bash tool (oracle)
and through the dsh-exec candidate, and write one JSON object to --out.

Usage: python3 tools/exec_probe.py --mode oracle|candidate --out FILE

Each probe maps to {"exit_code", "stdout", "stderr", "ms"}; candidate entries
also carry "timed_out" (and "error" when dsh-exec itself failed). Candidate
mode adds the timeout, leftovers and launch probes.
"""

import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import time

REPO = os.path.expanduser("~/dsh-rs")
DSH_EXEC = os.path.join(REPO, "target", "release", "dsh-exec")
TIMEOUT_MS = 10_000        # --timeout-ms for the regular probes
TIMEOUT_PROBE_MS = 2_000   # --timeout-ms for the timeout probe
LAUNCH_RUNS = 20

PROBES = [
    ("pwd", "pwd"),
    ("ids", "id -u; id -g"),
    ("streams", "printf out; printf err >&2; exit 3"),
    ("pid_ns", "echo $$; ps -e -o pid=,comm= | head -n 5"),
    ("write_ok", 'f=~/dsh-rs/scratch/probe-$$; touch "$f" && echo writable; rm -f "$f"'),
    ("write_denied", "touch /etc/dsh-probe 2>&1; echo rc=$?"),
    ("tmp_private", "ls -A /tmp | wc -l"),
    ("env_names", "env | cut -d= -f1 | sort"),
    ("quoting", 'printf \'%s|\' "a b" \'$HOME\' "$HOME"'),
    ("binary", r"printf 'ok\xff\xfeok'"),
]

LEFTOVERS_CMD = (
    "systemctl --user list-units --all --no-legend 'dsh-rs-exec-*' | wc -l ; "
    "pgrep -c -f 'sleep 30' || true"
)


def decode(raw: bytes) -> str:
    return raw.decode("utf-8", errors="replace")


def elapsed_ms(start: float) -> float:
    return round((time.monotonic() - start) * 1000.0, 1)


def run_oracle(command: str) -> dict:
    start = time.monotonic()
    proc = subprocess.run(["bash", "-c", command], cwd=REPO, capture_output=True)
    return {
        "exit_code": proc.returncode,
        "stdout": decode(proc.stdout),
        "stderr": decode(proc.stderr),
        "ms": elapsed_ms(start),
    }


def run_candidate(command: str, timeout_ms: int) -> dict:
    argv = [
        DSH_EXEC,
        "--cwd", REPO,
        "--root", REPO,
        "--timeout-ms", str(timeout_ms),
        "--", command,
    ]
    start = time.monotonic()
    proc = subprocess.run(argv, cwd=REPO, capture_output=True)
    ms = elapsed_ms(start)
    try:
        result = json.loads(decode(proc.stdout))
    except json.JSONDecodeError:
        result = {}
    if not isinstance(result, dict) or "error" in result:
        error = result.get("error", "dsh-exec produced no JSON") if isinstance(result, dict) else "dsh-exec produced no JSON"
        return {
            "exit_code": proc.returncode,
            "stdout": "",
            "stderr": decode(proc.stderr) + error,
            "ms": ms,
            "timed_out": False,
            "error": error,
        }
    return {
        "exit_code": result.get("exit_code"),
        "stdout": result.get("stdout", ""),
        "stderr": result.get("stderr", ""),
        "ms": ms,
        "timed_out": result.get("timed_out", False),
    }


def run_leftovers() -> dict:
    start = time.monotonic()
    proc = subprocess.run(["bash", "-c", LEFTOVERS_CMD], cwd=REPO, capture_output=True)
    return {
        "exit_code": proc.returncode,
        "stdout": decode(proc.stdout),
        "stderr": decode(proc.stderr),
        "ms": elapsed_ms(start),
    }


def run_launch() -> dict:
    samples = []
    for _ in range(LAUNCH_RUNS):
        samples.append(run_candidate("true", TIMEOUT_MS)["ms"])
    samples.sort()
    p90_index = max(0, math.ceil(0.9 * len(samples)) - 1)
    return {
        "runs": len(samples),
        "median_ms": statistics.median(samples),
        "p90_ms": samples[p90_index],
        "min_ms": samples[0],
        "max_ms": samples[-1],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", required=True, choices=["oracle", "candidate"])
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    results = {}
    if args.mode == "oracle":
        for name, command in PROBES:
            results[name] = run_oracle(command)
            print(f"{name}: ok", file=sys.stderr)
    else:
        for name, command in PROBES:
            results[name] = run_candidate(command, TIMEOUT_MS)
            print(f"{name}: ok", file=sys.stderr)
        results["timeout"] = run_candidate("sleep 30 & sleep 30", TIMEOUT_PROBE_MS)
        print("timeout: ok", file=sys.stderr)
        results["leftovers"] = run_leftovers()
        print("leftovers: ok", file=sys.stderr)
        results["launch"] = run_launch()
        print("launch: ok", file=sys.stderr)

    out_path = args.out
    parent = os.path.dirname(out_path)
    if parent:
        os.makedirs(parent, exist_ok=True)
    with open(out_path, "w", encoding="utf-8") as handle:
        json.dump(results, handle, indent=2)
        handle.write("\n")
    print(f"wrote {out_path}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
