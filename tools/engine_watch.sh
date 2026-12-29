#!/usr/bin/env bash
# engine_watch.sh — run the engine and bring it back when it dies on its own.
#
#   tools/engine_watch.sh COMMAND ARGS...
#
# Runs COMMAND and waits for it. If COMMAND ends with exit code 3 (the engine died) or
# 134 (a panic) after living at least WATCH_MIN_LIFE_S seconds (default 60), engine_watch
# prints one line with the time and the code, waits until no compute process is left on
# the card, and runs COMMAND again; the new run is watched the same way. Desktop processes
# do not count, however much memory they use (tools/gpu_compute.sh). The wait is capped at
# 240 s: if a compute process is still there after that, engine_watch names it and
# exits 1. In any other case it exits with COMMAND's code, so a signal (chao sends
# SIGTERM/SIGKILL, i.e. 128+sig, e.g. 143) and a failed load never restart.
#
# WATCH_GPU (default 0) is the card it waits for, as nvidia-smi numbers it; 0,1 waits for both cards.
#
# The minimum life is an environment variable, so the script can be tested with small fake
# commands and no model:
#   WATCH_MIN_LIFE_S=1 tools/engine_watch.sh bash -c 'sleep 2; exit 3'
# When nvidia-smi cannot report the processes (no driver visible), there is nothing to wait
# for and the restart goes on.
#
# Before each run engine_watch reads the oom_kill counter of the vmstat file
# (ENGINE_WATCH_VMSTAT, default /proc/vmstat) and again after it; if it grew during the run,
# the kernel killed something for lack of RAM and engine_watch does not restart: it prints
# one line with the time and exits with COMMAND's code. A missing file or line counts as 0.
set -u

MIN_LIFE=${WATCH_MIN_LIFE_S:-60}
GPU=${WATCH_GPU:-0}
VMSTAT=${ENGINE_WATCH_VMSTAT:-/proc/vmstat}
. "$(dirname "$(readlink -f "$0")")/gpu_compute.sh"

if (( $# == 0 )); then
  echo "usage: engine_watch.sh COMMAND ARGS..." >&2
  exit 2
fi

# oom_kill counter from the vmstat file; 0 when the file or the line is missing.
oom_kill_count() {
  local v=""
  [[ -f $VMSTAT ]] && v=$(awk '/^oom_kill /{v=$2} END{print v+0}' "$VMSTAT" 2>/dev/null)
  echo "${v:-0}"
}

# 0 when no compute process is on the GPU (or nvidia-smi cannot answer); 1 when one is still
# there after 240 s, with its pid and name in HOLDERS.
wait_gpu_free() {
  local i
  for ((i = 0; i < 240; i++)); do
    HOLDERS=$(compute_holders "$GPU")
    [[ -z $HOLDERS ]] && return 0
    sleep 1
  done
  return 1
}

while :; do
  t0=$(date +%s%N)
  oom0=$(oom_kill_count)
  "$@"
  code=$?
  oom1=$(oom_kill_count)
  t1=$(date +%s%N)
  life_ms=$(( (t1 - t0) / 1000000 ))
  if (( (code == 3 || code == 134) && life_ms >= MIN_LIFE * 1000 )); then
    if (( oom1 > oom0 )); then
      echo "$(date '+%Y-%m-%d %H:%M:%S') engine_watch: the kernel killed something for lack of RAM (oom_kill $oom0 -> $oom1); not restarting '$*'"
      exit $code
    fi
    echo "$(date '+%Y-%m-%d %H:%M:%S') engine_watch: '$*' exited $code after $((life_ms / 1000)) s; waiting until no compute process is on GPU $GPU"
    if ! wait_gpu_free; then
      echo "engine_watch: GPU $GPU still held after 240 s by: $HOLDERS; not restarting '$*'" >&2
      exit 1
    fi
    continue
  fi
  exit $code
done