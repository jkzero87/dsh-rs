#!/usr/bin/env bash
# engine_watch.sh — run the engine and bring it back when it dies on its own.
#
#   tools/engine_watch.sh COMMAND ARGS...
#
# Runs COMMAND and waits for it. If COMMAND ends with exit code 3 (the engine died) or
# 134 (a panic) after living at least WATCH_MIN_LIFE_S seconds (default 60), engine_watch
# prints one line with the time and the code, waits until nvidia-smi shows less than
# WATCH_FREE_MIB (default 500) MiB used, and runs COMMAND again; the new run is watched
# the same way. The GPU wait is capped at 240 s: if the card is still busy after that,
# engine_watch exits 1. In any other case it exits with COMMAND's code, so a signal
# (chao sends SIGTERM/SIGKILL, i.e. 128+sig, e.g. 143) and a failed load never restart.
#
# WATCH_GPU (default 0) is the card it waits for, as nvidia-smi numbers it.
#
# The two limits are environment variables, so the script can be tested with small fake
# commands and no model:
#   WATCH_MIN_LIFE_S=1 WATCH_FREE_MIB=999999 tools/engine_watch.sh bash -c 'sleep 2; exit 3'
# When nvidia-smi cannot report the memory (no driver visible), there is nothing to wait
# for and the restart goes on.
set -u

MIN_LIFE=${WATCH_MIN_LIFE_S:-60}
FREE_MIB=${WATCH_FREE_MIB:-500}
GPU=${WATCH_GPU:-0}

if (( $# == 0 )); then
  echo "usage: engine_watch.sh COMMAND ARGS..." >&2
  exit 2
fi

# The used MiB of the GPU; prints nothing when nvidia-smi cannot report it.
gpu_used_mib() {
  local out
  out=$(nvidia-smi -i "$GPU" --query-gpu=memory.used --format=csv,noheader,nounits 2>/dev/null | head -1)
  [[ $out =~ ^[0-9]+$ ]] && printf '%s' "$out"
}

# 0 when the GPU is under FREE_MIB (or unmeasurable); 1 when still busy after 240 s.
wait_gpu_free() {
  local i used
  for ((i = 0; i < 240; i++)); do
    used=$(gpu_used_mib)
    [[ -z $used ]] && return 0
    (( used < FREE_MIB )) && return 0
    sleep 1
  done
  return 1
}

while :; do
  t0=$(date +%s%N)
  "$@"
  code=$?
  t1=$(date +%s%N)
  life_ms=$(( (t1 - t0) / 1000000 ))
  if (( (code == 3 || code == 134) && life_ms >= MIN_LIFE * 1000 )); then
    echo "$(date '+%Y-%m-%d %H:%M:%S') engine_watch: '$*' exited $code after $((life_ms / 1000)) s; waiting for the GPU under ${FREE_MIB} MiB"
    if ! wait_gpu_free; then
      echo "engine_watch: GPU still at $(gpu_used_mib) MiB after 240 s; not restarting '$*'" >&2
      exit 1
    fi
    continue
  fi
  exit $code
done