#!/usr/bin/env bash
# engine_return.sh — bring an engine back after the guard stopped it.
#
#   tools/engine_return.sh GPU PORT      GPU is 0, 1 or both
#
# Does nothing and says why in one line when the port is already listening, or when it
# brought the same GPU back less than 600 s ago (the stamp
# ~/.local/state/llmstack/return_<GPU> holds the time in seconds). Otherwise it writes the
# stamp, waits 5 s, checks the port again and runs <this script's folder>/manifiestate_rust
# with ENGINE_GPU, ENGINE_PORT and ENGINE_FOLLOW=0, under setsid and stdin from /dev/null;
# that script already waits until the card has no compute process. RETURN_START replaces the
# path of manifiestate_rust, for a test. Each line printed starts with the date and
# "engine_return:".
set -u

GPU=${1:-}
PORT=${2:-}

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') engine_return: $*"; }
listening() { [[ -n $(ss -Htln "sport = :$1" 2>/dev/null) ]]; }

if (( $# != 2 )) || [[ ! $GPU =~ ^(0|1|both)$ ]] || [[ ! $PORT =~ ^[0-9]+$ ]]; then
  log "usage: engine_return.sh <0|1|both> <port>"
  exit 2
fi

if listening "$PORT"; then
  log "port $PORT is already listening; doing nothing"
  exit 0
fi

RUN=~/.local/state/llmstack
STAMP=$RUN/return_$GPU
NOW=$(date +%s)
if [[ -f $STAMP ]]; then
  LAST=$(<"$STAMP")
  if [[ $LAST =~ ^[0-9]+$ ]] && (( NOW - LAST < 600 )); then
    log "GPU $GPU was brought back $(( NOW - LAST )) s ago (< 600 s); doing nothing"
    exit 0
  fi
fi

mkdir -p "$RUN"
echo "$NOW" > "$STAMP"
log "bringing GPU $GPU back on port $PORT"
sleep 5
if listening "$PORT"; then
  log "port $PORT is listening again; not starting"
  exit 0
fi

DIR=$(dirname "$(readlink -f "$0")")
START=${RETURN_START:-$DIR/manifiestate_rust}
ENGINE_GPU=$GPU ENGINE_PORT=$PORT ENGINE_FOLLOW=0 setsid "$START" </dev/null