#!/usr/bin/env bash
# tools/capture.sh - the capture run of the E5b bridge: basalt-e5 with E5_MODE=capture reads IN.jsonl (session,
# kind, ids, spans), saves the draft model's training rows into OUT (OUT/<session>.npy and OUT/index.jsonl,
# resumable) and Juan runs it under tools/gpu_check.sh:
#   tools/gpu_check.sh --max-minutes 60 capture -- bash tools/capture.sh IN.jsonl OUT [limit]
# MODEL is the model the production server starts: the MODEL path of ~/bin/manifiestate_qwen4. When the
# environment variable CAPTURE_MODEL is set and not empty, it is the model, and the script stops with an
# error when that file does not exist. basalt-e5 runs
# with --serve --model MODEL --max-context 131072 --kv int8 --drafter dflash2 --max-running 1 --gpu 0
# --prompt-cache 0, stdin from /dev/null; the progress lines go to stderr. The script refuses to start with less
# than 12 GB free on the disk of OUT.
set -u

if [ $# -lt 2 ] || [ $# -gt 3 ]; then
  echo "usage: tools/capture.sh IN.jsonl OUT [limit]" >&2
  exit 1
fi
IN=$1
OUT=$2
LIMIT=${3:-}

REPO=$(cd "$(dirname "$0")/.." && pwd)
BIN=$REPO/scratch/e5/basalt-011-src/bin

# MODEL is the model the production server starts: the MODEL path of ~/bin/manifiestate_qwen4. When
# CAPTURE_MODEL is set and not empty, it is the model, and a missing file stops the script with an error.
if [ -n "${CAPTURE_MODEL:-}" ]; then
  MODEL=$CAPTURE_MODEL
  if [ ! -e "$MODEL" ]; then
    echo "capture: CAPTURE_MODEL $MODEL does not exist" >&2
    exit 1
  fi
else
  MODEL=$(sed -n 's|^MODEL=||p' "$HOME/bin/manifiestate_qwen4" | head -n1)
  if [ -z "$MODEL" ]; then
    echo "capture: ~/bin/manifiestate_qwen4 carries no MODEL line" >&2
    exit 1
  fi
fi
if [ ! -f "$IN" ]; then
  echo "capture: $IN does not exist" >&2
  exit 1
fi

mkdir -p "$OUT"

# The disk of OUT must hold 12 GB free: the rows are one uint8 byte per float of a 2048-float row.
FREE_KB=$(df -kP "$OUT" | awk 'NR==2 {print $4}')
if [ "$FREE_KB" -lt $((12 * 1024 * 1024)) ]; then
  echo "capture: the disk of $OUT holds $FREE_KB KiB free, less than 12 GB" >&2
  exit 1
fi

ENVIRON=(E5_MODE=capture E5_REQUESTS="$IN" E5_OUT="$OUT")
if [ -n "$LIMIT" ]; then
  ENVIRON+=(E5_LIMIT="$LIMIT")
fi

env "${ENVIRON[@]}" "$BIN/basalt-e5" --serve --model "$MODEL" --max-context 131072 --kv int8 \
  --drafter dflash2 --max-running 1 --gpu 0 --prompt-cache 0 </dev/null
code=$?
if [ $code -ne 0 ]; then
  echo "capture: basalt-e5 failed (exit $code)" >&2
  exit $code
fi
exit 0