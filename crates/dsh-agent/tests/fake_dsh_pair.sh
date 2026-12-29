#!/bin/sh
# fake_dsh_pair — the fake `dsh-pair` the pairturn tests use: never a real
# engine and it writes no file. It is invoked as `dsh-pair go --repo DIR
# GOAL`: `--repo` takes its value, the last argument is the goal. It writes
# one JSON object per line on stdout and nothing else there; everything
# else goes to stderr. It is steered only by environment variables, which
# each test sets in a wrapper script of its own temporary folder, never
# with std::env::set_var, because the tests run at the same time:
#
# FAKE_PAIR_MODE (default `wire`, also when unset):
#   wire     the whole wire: the plan line, then for agent A task 0 and
#            agent B task 1 a step line with started true, three frame
#            lines (session.event, session.delta, session.status) and a
#            step line with started false, then the final line.
#            FAKE_PAIR_FINAL_TEXT overrides the final text,
#            FAKE_PAIR_FINAL_OK=0 makes ok false.
#   approval after the first step line, one frame line whose inner frame
#            is an approval/request of id 7; it reads one stdin line,
#            requires it to be `{"kind":"approval","agent":"A","id":7,
#            "outcome":TEXT}`, then prints the final line with the text
#            `approved: TEXT`; on EOF or a mismatched line it writes
#            `fake dsh-pair: no approval` to stderr and exits 1 with no
#            final line.
#   slow     the plan line, a TERM trap that prints the final
#            `{"kind":"final","ok":false,"text":"interrupted"}` and exits
#            0, then it waits FAKE_PAIR_SLOW_SECS seconds (default 30, as
#            sleep in the background plus wait so the trap runs at once)
#            before printing the final line.
#   nofinal  the plan line and one step line, then `fake dsh-pair: boom`
#            and `fake dsh-pair: last line` on stderr, and exit 1 with no
#            final line.
set -u

[ "${1:-}" = "go" ] || {
    echo "usage: go --repo DIR GOAL" >&2
    exit 2
}
shift

repo=""
goal=""
while [ $# -gt 0 ]; do
    case "$1" in
        --repo)
            repo="${2:-}"
            shift 2
            ;;
        *)
            goal="$1"
            shift
            ;;
    esac
done

mode="${FAKE_PAIR_MODE:-wire}"

# The goal as a JSON string: backslash, quote and newline escaped — the
# wire is one compact JSON object per line, and a later turn's goal
# carries the history over newlines.
goal_json=$(printf '%s' "$goal" \
    | awk '{gsub(/\\/,"\\\\"); gsub(/"/,"\\\""); if (NR > 1) printf "\\n"; printf "%s", $0}')

# The one line of each kind of the wire, as out_line_json builds it.
plan_line() {
    printf '{"kind":"plan","plan":{"goal":"%s","tasks":[{"title":"one","files":["a.txt"],"minutes":10,"review":true},{"title":"two","files":["b.txt"],"minutes":10,"review":true}]}}\n' \
        "$goal_json"
}

step_line() {
    printf '{"kind":"step","agent":"%s","task":%s,"title":"%s","step":"write","started":%s}\n' \
        "$1" "$2" "$3" "$4"
}

frame_line() {
    printf '{"kind":"frame","agent":"%s","task":%s,"frame":%s}\n' "$1" "$2" "$3"
}

final_line() {
    printf '{"kind":"final","ok":%s,"text":"%s"}\n' "$1" "$2"
}

# The three frames of one agent step: an event, a delta and a status.
step_frames() {
    frame_line "$1" "$2" '{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":{"type":"tool_call","data":{"name":"bash"}}}}'
    frame_line "$1" "$2" '{"jsonrpc":"2.0","method":"session.delta","params":{"sessionId":"fake","text":"working"}}'
    frame_line "$1" "$2" '{"jsonrpc":"2.0","method":"session.status","params":{"sessionId":"fake","status":"working"}}'
}

case "$mode" in
wire)
    plan_line
    step_line A 0 one true
    step_frames A 0
    step_line A 0 one false
    step_line B 1 two true
    step_frames B 1
    step_line B 1 two false
    text="${FAKE_PAIR_FINAL_TEXT:-done: one, two}"
    ok=true
    [ "${FAKE_PAIR_FINAL_OK:-1}" = "0" ] && ok=false
    final_line "$ok" "$text"
    ;;
approval)
    plan_line
    step_line A 0 one true
    frame_line A 0 '{"jsonrpc":"2.0","id":7,"method":"approval/request","params":{"sessionId":"fake","toolName":"bash"}}'
    # One stdin line: it must be the approval answer for agent A and id 7;
    # the outcome is the text between the prefix and the closing brace.
    line=""
    IFS= read -r line || line=""
    outcome=$(printf '%s' "$line" \
        | sed -ne 's/^{"kind":"approval","agent":"A","id":7,"outcome":"\(.*\)"}$/\1/p')
    if [ -n "$outcome" ]; then
        final_line true "approved: $outcome"
    else
        echo "fake dsh-pair: no approval" >&2
        exit 1
    fi
    ;;
slow)
    plan_line
    # The trap prints the final line at once when SIGTERM stops the run.
    trap 'final_line false interrupted; exit 0' TERM
    secs="${FAKE_PAIR_SLOW_SECS:-30}"
    sleep "$secs" &
    sleep_pid=$!
    wait "$sleep_pid" 2>/dev/null || :
    final_line true "slow done"
    ;;
nofinal)
    plan_line
    step_line A 0 one true
    echo "fake dsh-pair: boom" >&2
    echo "fake dsh-pair: last line" >&2
    exit 1
    ;;
*)
    echo "fake dsh-pair: unknown mode $mode" >&2
    exit 2
    ;;
esac