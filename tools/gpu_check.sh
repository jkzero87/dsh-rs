#!/usr/bin/env bash
# gpu_check.sh: run one command on the GPU while production (:8094) is stopped, then ALWAYS bring
# back the engine that was running. Two engines can listen on :8094: the Rust one, started by
# ~/bin/manifiestate_rust, and Qwen4 on Basalt, started by ~/bin/manifiestate_qwen4. Both starters
# print a line that begins with "Qwen4 ready on", so the restore works with either.
#
#   tools/gpu_check.sh [--max-minutes N] NAME -- COMMAND...
#   tools/gpu_check.sh --restore          # only make sure production is up (no command)
#   tools/gpu_check.sh --status           # is a run active? is production up? which starter?
#   tools/gpu_check.sh --starter-for CMDLINE  # which starter that command line needs
#
# Steps: take the lock (refuse if another run is active) -> write the starter of the engine that is
# running to $GPU_ROOT/.starter -> ~/bin/chao -> wait until the GPU is free (no compute process left
# on GPU 0; desktop processes do not count, see tools/gpu_compute.sh) -> run COMMAND in its
# own session -> restore production (the starter of the engine that was running: GPU_CHECK_START if
# set, else $GPU_ROOT/.starter, else the default ~/bin/manifiestate_rust) and wait until :8094
# answers /v1/models.
#
# Results in scratch/gpu/NAME/ (an older NAME/ is renamed NAME.<stamp>/):
#   stdout, stderr      the command's output
#   exit_code           the command's exit code; 124 = timeout, 130 = Ctrl+C, 129 = terminal closed
#                       (SIGHUP), 143 = SIGTERM
#   duration_s          the command's wall time
#   gpu_check.log       what this script did, with timestamps
#   meta.json           all of the above plus the command line, the starter used and the restore outcome
# The command gets GPU_CHECK_DIR (the absolute results dir) in its environment.
#
# Restore runs on normal exit, on failure, on Ctrl+C, on timeout (default 30 minutes), on SIGTERM
# and on SIGHUP (terminal closed). Signals that arrive during the restore are ignored, so the
# restore always finishes. If this script is SIGKILLed, a detached guardian process (it holds the
# lock too) notices and restores production.
# Exit code: the command's (or 124/129/130/143); 90 = production could not be restored;
# 91 = refused (another run active, bad usage); 92 = GPU never became free.
set -u
trap ':' PIPE           # a handler, not ignore: children must not inherit an ignored SIGPIPE

REPO=$(cd "$(dirname "$0")/.." && pwd)
GPU_ROOT=$REPO/scratch/gpu
LOCK=$GPU_ROOT/.lock
KEYFILE=${GPU_CHECK_KEYFILE:-/home/jkzero/.config/llama/api_key}
CHAO=${GPU_CHECK_STOP:-/home/jkzero/bin/chao}
# the two production starters; the Rust engine is the default
STARTER_RUST=$HOME/bin/manifiestate_rust
STARTER_QWEN4=$HOME/bin/manifiestate_qwen4
DEFAULT_STARTER=$STARTER_RUST
PORT=8094
mkdir -p "$GPU_ROOT"

LOGF=/dev/null
now() { date '+%Y-%m-%d %H:%M:%S'; }
# say: to the terminal (if it is still there) and to the run log
say() { local m; m="[gpu_check $(now)] $*"; echo "$m" >>"$LOGF" 2>/dev/null; echo "$m" >&2 2>/dev/null || true; }

# The key goes to curl through a header file on stdin, never on argv or stdout.
prod_up() {
  printf 'Authorization: Bearer %s\n' "$(head -1 "$KEYFILE")" |
    curl -sf -m 5 -H @- "http://127.0.0.1:$PORT/v1/models" >/dev/null 2>&1
}
port_pid() { ss -Htlnp "sport = :$1" | grep -oP 'pid=\K[0-9]+' | head -1; }
. "$REPO/tools/gpu_compute.sh"
GPU=0                   # production's card
# never the desktop's own processes: clear_gpu kills what this lists
gpu_pids() { compute_procs "$GPU" | cut -d' ' -f1; }

# starter_for CMDLINE: the starter that starts the engine this command line belongs to.
# "engine-server" -> the Rust starter; "basalt" -> the Basalt starter; anything else or empty ->
# the Rust starter, the default.
starter_for() {
  case ${1:-} in
    *engine-server*) echo "$STARTER_RUST" ;;
    *basalt*)        echo "$STARTER_QWEN4" ;;
    *)               echo "$DEFAULT_STARTER" ;;
  esac
}

# the command line of the process that listens on :8094, with its NUL bytes turned into spaces.
# Fails (returns 1) if nothing listens or /proc/PID/cmdline cannot be read.
engine_cmdline() {
  local pid cl
  pid=$(port_pid "$PORT")
  [[ -n $pid ]] || return 1
  cl=$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || return 1
  [[ -n $cl ]] || return 1
  printf '%s' "$cl"
}

# resolve_start: the starter restore uses, in this order: GPU_CHECK_START if it is set, the path in
# $GPU_ROOT/.starter if that file exists and points to something executable, the default. Read when
# restore starts, not at the top of the script: the guardian is another process and must find it too.
resolve_start() {
  if [[ -n ${GPU_CHECK_START:-} ]]; then echo "$GPU_CHECK_START"; return; fi
  local s
  if [[ -f $GPU_ROOT/.starter ]]; then
    s=$(cat "$GPU_ROOT/.starter" 2>/dev/null)
    [[ -n $s && -x $s ]] && { echo "$s"; return; }
  fi
  echo "$DEFAULT_STARTER"
}

# restore: production up, or 1. Starts the chosen starter detached, waits for its "Qwen4 ready"
# line (or /v1/models), then kills only the starter's `tail -f` (the server itself is setsid+nohup).
restore() {
  if prod_up; then say "production already up"; return 0; fi
  # the starter is chosen here, not at the top of the script: the guardian is another process
  START=$(resolve_start)
  local try out pid sid i
  for try in 1 2; do
    out=$GPU_ROOT/.restore-$(date +%Y%m%d_%H%M%S).log
    if [[ -n $(port_pid $PORT) ]]; then
      say "restore: :$PORT listens but /v1/models does not answer; running chao first"
      "$CHAO" >>"$out" 2>&1 9>&-
    fi
    say "restore try $try: starting production ($START, log $out)"
    # setsid may fork, so the new session writes its own id (its leader's pid) to a file
    rm -f "$out.sid"
    setsid -w bash -c 'echo $$ >"$0"; exec nohup "$1"' "$out.sid" "$START" >"$out" 2>&1 </dev/null 9>&- &
    pid=$!
    for ((i = 0; i < 50; i++)); do [[ -s $out.sid ]] && break; sleep 0.1; done
    sid=$(cat "$out.sid" 2>/dev/null)
    for ((i = 0; i < 660; i++)); do
      grep -q '^Qwen4 ready on' "$out" 2>/dev/null && break
      kill -0 "$pid" 2>/dev/null || break
      sleep 1
    done
    # the starter now only runs `tail -f`; end it (its whole session, the server is in another one)
    [[ -n $sid ]] && kill -- -"$sid" 2>/dev/null
    rm -f "$out.sid"
    for ((i = 0; i < 30; i++)); do prod_up && break; sleep 1; done
    if prod_up; then
      say "production up: $(grep -m1 '^Qwen4 ready on' "$out")"
      return 0
    fi
    say "restore try $try failed; last lines of $out:"
    tail -5 "$out" | while IFS= read -r l; do say "  $l"; done
    "$CHAO" >>"$out" 2>&1 9>&-
  done
  return 1
}

kill_cmd() {
  [[ -n $CMD_PID ]] || return 0
  local i
  kill -0 -- -"$CMD_PID" 2>/dev/null || return 0
  kill -TERM -- -"$CMD_PID" 2>/dev/null
  for ((i = 0; i < 15; i++)); do kill -0 -- -"$CMD_PID" 2>/dev/null || break; sleep 1; done
  if kill -0 -- -"$CMD_PID" 2>/dev/null; then
    say "command group $CMD_PID still alive after 15 s: SIGKILL"
    kill -KILL -- -"$CMD_PID" 2>/dev/null
    sleep 1
  fi
}

# Anything the command left on the GPU (a process that escaped its group) must go before the
# production start, which needs the VRAM. Only our own processes are touched.
clear_gpu() {
  local p i left
  for ((i = 0; i < 20; i++)); do
    left=""
    for p in $(gpu_pids); do
      [[ $(stat -c %U /proc/"$p" 2>/dev/null) == "$USER" ]] && left+="$p "
    done
    [[ -z $left ]] && return 0
    if (( i == 0 )); then say "leftover GPU processes: $left; SIGTERM"; kill $left 2>/dev/null
    elif (( i == 10 )); then say "leftover GPU processes: $left; SIGKILL"; kill -9 $left 2>/dev/null; fi
    sleep 1
  done
  say "GPU still used by: $(compute_holders "$GPU")"
}

usage() { sed -n '2,17p' "$0" >&2; exit 91; }

# ---- --starter-for / --restore / --status / --guardian -------------------------------------------
case ${1:-} in
  --starter-for)
    starter_for "${2:-}"
    exit 0 ;;
  --status)
    if flock -n "$LOCK" true 2>/dev/null; then echo "no run active"; else echo "a run is active ($(cat "$GPU_ROOT/.active" 2>/dev/null))"; fi
    if prod_up; then echo "production up"; else echo "production DOWN"; fi
    if cl=$(engine_cmdline); then
      echo "restore would use starter: $(starter_for "$cl")"
    else
      echo "restore would use starter: unknown (default: $DEFAULT_STARTER)"
    fi
    exit 0 ;;
  --restore)
    exec 9>>"$LOCK"
    if ! flock -n 9; then echo "gpu_check: a run is active ($(cat "$GPU_ROOT/.active" 2>/dev/null)); it restores production itself" >&2; exit 91; fi
    trap 'say "signal ignored during restore"' INT TERM HUP
    restore; exit $(( $? ? 90 : 0 )) ;;
  --guardian)
    # internal: started detached with the lock fd 9 inherited. Waits for the run's pid to end; if
    # production is not up then (the run was SIGKILLed), restores it. Killed by the run on a
    # normal end.
    trap 'say "guardian: signal ignored"' INT HUP
    watched=$2; LOGF=$3
    while kill -0 "$watched" 2>/dev/null; do sleep 1 9>&-; done
    say "guardian: run $watched ended without its own restore; restoring"
    CMD_PID=$(cat "$4" 2>/dev/null)
    kill_cmd; rm -f "$4"; clear_gpu
    restore; rc=$?
    rm -f "$GPU_ROOT/.active"
    exit $rc ;;
esac

# ---- arguments -------------------------------------------------------------------------------------
MAXMIN=30
if [[ ${1:-} == --max-minutes ]]; then
  [[ ${2:-} =~ ^[0-9]+([.][0-9]+)?$ ]] || usage
  MAXMIN=$2; shift 2
fi
NAME=${1:-}
[[ $NAME =~ ^[A-Za-z0-9._-]+$ && ${2:-} == -- && $# -ge 3 ]] || usage
shift 2
MAXSEC=$(awk -v m="$MAXMIN" 'BEGIN { s = int(m * 60 + 0.5); print (s < 1 ? 1 : s) }')

# ---- lock: one run at a time ------------------------------------------------------------------------
exec 9>>"$LOCK"
if ! flock -n 9; then
  echo "gpu_check: another run is active ($(cat "$GPU_ROOT/.active" 2>/dev/null)); refusing to start" >&2
  exit 91
fi
echo "$NAME pid $$ since $(now)" >"$GPU_ROOT/.active"

OUT=$GPU_ROOT/$NAME
[[ -e $OUT ]] && mv "$OUT" "$OUT.$(date +%Y%m%d_%H%M%S)"
mkdir -p "$OUT"
LOGF=$OUT/gpu_check.log
say "run $NAME: max ${MAXSEC}s: $*"

# guardian: restores production if this script dies without doing it (SIGKILL). It inherits fd 9,
# so the lock stays held until it is done.
# setsid -f: it is reparented away from this script, so killing this script's whole process tree
# (as a closing terminal app or an agent harness does) does not reach it.
setsid -f bash -c 'echo $$ >"$0"; exec nohup "$1" --guardian "$2" "$3" "$4"' \
  "$OUT/.gsid" "$REPO/tools/gpu_check.sh" $$ "$LOGF" "$OUT/.sid" </dev/null >/dev/null 2>&1
for ((i = 0; i < 50; i++)); do [[ -s $OUT/.gsid ]] && break; sleep 0.1; done
GUARD=$(cat "$OUT/.gsid" 2>/dev/null)
rm -f "$OUT/.gsid"

CMD_PID=""
CMD_RC=""
REASON=""
T0=""
DUR=""
RESTORED=no
FINISHED=0
RUN_STARTER=""
cl=""

json_str() { python3 -c 'import json,sys; print(json.dumps(sys.argv[1]))' "$1"; }

finish() {
  (( FINISHED )) && return
  FINISHED=1
  # the restore must finish whatever arrives now. A handler, not `trap ''`: an ignored signal
  # would be inherited by the production server started below.
  trap 'say "signal ignored during cleanup/restore"' INT TERM HUP
  kill_cmd
  if [[ -n $T0 && -z $DUR ]]; then DUR=$(awk -v a="$T0" -v b="$(date +%s.%N)" 'BEGIN { printf "%.1f", b - a }'); fi
  [[ -n $CMD_RC ]] && echo "$CMD_RC" >"$OUT/exit_code"
  [[ -n $DUR ]] && echo "$DUR" >"$OUT/duration_s"
  say "command ended: exit_code=${CMD_RC:-none} reason=${REASON:-} duration=${DUR:-}s"
  clear_gpu
  if restore; then RESTORED=yes; else RESTORED=no; say "PRODUCTION NOT RESTORED"; fi
  [[ -n $GUARD ]] && kill "$GUARD" 2>/dev/null
  {
    printf '{"name": %s, "command": %s, "max_seconds": %s, ' "$(json_str "$NAME")" "$(json_str "$*")" "$MAXSEC"
    printf '"exit_code": %s, "reason": %s, "duration_s": %s, "production_restored": %s, "starter": %s}\n' \
      "${CMD_RC:-null}" "$(json_str "${REASON:-}")" "${DUR:-null}" "$([[ $RESTORED == yes ]] && echo true || echo false)" "$(json_str "${RUN_STARTER:-}")"
  } >"$OUT/meta.json"
  rm -f "$GPU_ROOT/.active" "$OUT/.sid"
}
CMDLINE="$*"
on_signal() { REASON=$1; CMD_RC=$2; say "got $1"; finish "$CMDLINE"; exit "$CMD_RC"; }
trap 'on_signal SIGINT 130' INT
trap 'on_signal SIGTERM 143' TERM
trap 'on_signal SIGHUP 129' HUP
trap 'finish "$CMDLINE"' EXIT

# ---- stop production, wait for the GPU -------------------------------------------------------------
# remember which engine is running now, so the restore (and the guardian, another process) brings
# back the same one: the starter of the :8094 process goes to $GPU_ROOT/.starter. It stays there
# after this run: a later --restore uses it too.
if cl=$(engine_cmdline); then
  RUN_STARTER=$(starter_for "$cl")
  say "running engine on :$PORT: $cl"
else
  RUN_STARTER=$DEFAULT_STARTER
  say "no readable engine on :$PORT; the default starter will be used"
fi
echo "$RUN_STARTER" >"$GPU_ROOT/.starter"
say "starter for the restore: $RUN_STARTER ($GPU_ROOT/.starter)"
say "stopping production"
"$CHAO" >>"$LOGF" 2>&1 9>&-
for ((i = 0; i < 240; i++)); do
  holders=$(compute_holders "$GPU")
  [[ -z $holders ]] && break
  sleep 1
done
if [[ -n $holders ]]; then
  say "GPU $GPU still held after 240 s by: $holders; not running the command"
  REASON="gpu busy"; finish "$CMDLINE"; exit 92
fi
say "GPU $GPU free (no compute process)"

# ---- run the command in its own session, with the time limit ----------------------------------------
T0=$(date +%s.%N)
# setsid -w: $! stays alive until the command ends and gives its exit code; the command's own
# session (the group to kill) is the pid it writes to .sid (setsid may fork).
GPU_CHECK_DIR=$OUT setsid -w bash -c 'echo $$ >"$0"; exec "$@"' "$OUT/.sid" "$@" \
  >"$OUT/stdout" 2>"$OUT/stderr" </dev/null 9>&- &
WAIT_PID=$!
for ((i = 0; i < 50; i++)); do [[ -s $OUT/.sid ]] && break; sleep 0.1; done
CMD_PID=$(cat "$OUT/.sid" 2>/dev/null)      # the file stays for the guardian until finish
deadline=$(( $(date +%s) + MAXSEC ))
while kill -0 "$WAIT_PID" 2>/dev/null; do
  if (( $(date +%s) >= deadline )); then
    REASON="timeout after ${MAXSEC}s"; CMD_RC=124
    say "$REASON"
    break
  fi
  sleep 0.5 & wait $!          # `wait` so a signal is handled at once
done
if [[ -z $CMD_RC ]]; then
  wait "$WAIT_PID"; CMD_RC=$?
  REASON="exited"
  DUR=$(awk -v a="$T0" -v b="$(date +%s.%N)" 'BEGIN { printf "%.1f", b - a }')
fi
finish "$CMDLINE"
trap - EXIT
[[ $RESTORED == yes ]] || exit 90
exit "$CMD_RC"
