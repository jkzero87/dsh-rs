#!/bin/sh
# fake_serve — the fake `dsh-rs serve` the go_serve tests use: never a real
# engine. It is spawned as
# `setpriv --pdeathsig KILL -- <script> serve --cwd DIR --effort high
# --base-url URL --sessions-dir DIR --max-steps 1000`. It reads JSON-RPC
# lines on stdin and writes one JSON object per line on stdout and nothing
# else there; everything else goes to stderr. It writes no file outside
# --cwd and FAKE_SERVE_STATE. It is steered only by environment variables,
# which each test sets in a wrapper script of its own temporary folder,
# never with std::env::set_var, because the tests run at the same time:
#
# FAKE_SERVE_MODE (default `auto`):
#   complete  answers every prompt with assistant text `done` and a
#             completed turn/end.
#   approval  first sends an approval/request of id 99, reads one stdin line
#             (the client's result; it must carry `"id":99` and `"result"`,
#             else `fake serve: no approval answer` on stderr and exit 1),
#             then completes with assistant text `done after approval`.
#   error     ends the turn with turn/end kind `error`, message `fake boom`,
#             code UNKNOWN.
#   exit      exits 3 after `initialize`, with no turn/end.
#   slow      sleeps 30 seconds before answering `session/prompt`.
#   answer    answers every prompt with assistant text
#             `{"answer":"no change needed"}`; FAKE_SERVE_ANSWER overrides
#             the text.
#   text      answers every prompt with plain text and no JSON: the first
#             FAKE_SERVE_TEXT_FIRST, the later ones FAKE_SERVE_TEXT_SECOND.
#   auto      classifies the prompt before the mode applies: a prompt
#             containing COVERAGE is the coverage check of go, answering
#             FAKE_SERVE_COVER (default {"missing":[]}) on the first reply
#             and FAKE_SERVE_COVER_SECOND (default {"missing":[]}) on the
#             later ones (the counter file $FAKE_SERVE_STATE/.fake-covers);
#             a prompt containing SCHEMA and GOAL is the planner; a prompt
#             starting `Another agent has just made` is a review; a prompt
#             starting `Another agent is writing a piece of work right now`
#             or `Nobody has started this piece` is the work ahead, and
#             FAKE_SERVE_AHEAD steers it: `default` does what a write or fix
#             does in the copy — the words "ahead work" appended to the
#             first file, committed as "ahead work" — `approval` sends
#             the approval/request of id 99 and reads the answer like the
#             approval mode, and `slow` sleeps 30 seconds before answering;
#             any other prompt is a write or fix, which FAKE_SERVE_WRITE_SLOW
#             makes sleep 5 seconds first.
#             The planner answers FAKE_SERVE_PLAN or the default two-task
#             plan (goal `ship`, tasks `one` on a.txt and `two` on b.txt,
#             10 minutes each, review true, no needs) on the first reply,
#             and FAKE_SERVE_PLAN_SECOND or the default plan on the later
#             ones (the counter file $FAKE_SERVE_STATE/.fake-plans, as the
#             text mode's .fake-texts); a write or fix takes
#             the first `- <file>` under `YOUR FILES` in the prompt, appends
#             `fake` to <cwd>/<file>, runs `git -C <cwd> add -A` and
#             `git -C <cwd> commit -qm fake`, and answers `done`; a review
#             uses the counter file $FAKE_SERVE_STATE/.fake-reviews
#             (FAKE_SERVE_STATE default: the parent of --cwd, created when
#             missing): the first review answers `TRIED:` then
#             `- the request => MISSING` then `FAULTS: 1`, and later reviews
#             answer `TRIED:` then `- the request => a.txt:1` then
#             `FAULTS: none`.
#
# FAKE_SERVE_RESUME (default `ok`): the answer of `session/resume`. `ok`
#             answers `{}`; `error` answers an error frame with the message
#             `fake resume boom`.
# FAKE_SERVE_RECORD (default empty): when set, every line the client sends
#             is appended to that file, one per line, before the fake acts
#             on it.
# FAKE_SERVE_AHEAD (default `default`): what the work-ahead prompt of the
#             auto mode does — see the auto entry above.
# FAKE_SERVE_WRITE_ENDS (default empty): a comma-separated list, one word
#             per write in order — the last repeats; a word all, part or
#             nothing ends that write's answer with the "AHEAD:" line.
# FAKE_SERVE_WRITE_SLOW (default empty): when set, the write or fix branch
#             of the auto mode sleeps 5 seconds before its work.
#
# Every turn answers the receipt of `session/prompt` first (the real server
# sends it before the turn runs, so it does not end the step), then emits,
# in order: one `session.status` running, one `session.delta` (step 1, kind
# text), one `session.event` assistant/message with the turn's text, and one
# `session.event` turn/end of the mode's kind. The client's lines are the
# compact ones dsh-pair's serve client writes: `{"jsonrpc":"2.0","id":N,
# "method":...,"params":{...}}`, so the id is read from the head and the
# prompt text from `"text":"` up to the closing `"}]}}`.
set -u

[ "${1:-}" = "serve" ] || {
    echo "usage: serve --cwd DIR --effort E --base-url U --sessions-dir D --max-steps N" >&2
    exit 2
}
shift

cwd=""
while [ $# -gt 0 ]; do
    case "$1" in
        --cwd)
            cwd="${2:-}"
            shift 2
            ;;
        --sessions-dir | --effort | --base-url | --max-steps)
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done

mode="${FAKE_SERVE_MODE:-auto}"

# One JSON object per line on stdout, and nothing else there.
emit() {
    printf '%s\n' "$1"
}

# The text as a JSON string: backslash and quote escaped.
escape() {
    printf '%s' "$1" | sed -z -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/\n/\\n/g'
}

# The two turn/end events: the completed one and the error one, as the real
# server's session_log writes them (the reason's kind in data.reason.kind,
# an error's message in data.reason.error.message).
end_completed='{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":{"type":"turn/end","data":{"turn":1,"reason":{"kind":"completed"}}}}}'
end_error='{"jsonrpc":"2.0","method":"session.event","params":{"sessionId":"fake","event":{"type":"turn/end","data":{"turn":1,"reason":{"kind":"error","error":{"message":"fake boom","code":"UNKNOWN"}}}}}}'

# The frames of one turn after its receipt: the status, one delta, the
# assistant message with $1 (already escaped) and the turn/end of $2.
turn_frames() {
    emit '{"jsonrpc":"2.0","method":"session.status","params":{"sessionId":"fake","status":"running"}}'
    emit '{"jsonrpc":"2.0","method":"session.delta","params":{"sessionId":"fake","step":1,"kind":"text","text":"working"}}'
    emit "{\"jsonrpc\":\"2.0\",\"method\":\"session.event\",\"params\":{\"sessionId\":\"fake\",\"event\":{\"type\":\"assistant/message\",\"data\":{\"turn\":1,\"step\":1,\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]}}}}}"
    emit "$2"
}

while IFS= read -r line; do
    # The record of every line the client sends, when the test asks for it.
    if [ -n "${FAKE_SERVE_RECORD:-}" ]; then
        printf '%s\n' "$line" >>"$FAKE_SERVE_RECORD"
    fi
    case "$line" in
        *'"method":"initialize"'*)
            # The id of the request: the client's compact line puts it right
            # after the jsonrpc version, before the method.
            rid=${line#*'"id":'}
            rid=${rid%%,*}
            case "$rid" in ''|*[!0-9]*) rid=1 ;; esac
            emit "{\"jsonrpc\":\"2.0\",\"id\":${rid},\"result\":{\"serverInfo\":{\"name\":\"fake-serve\",\"version\":\"0\"}}}"
            if [ "$mode" = "exit" ]; then
                # The child exits after initialize with no turn/end.
                exit 3
            fi
            ;;
        *'"method":"session/resume"'*)
            # The answer of the resume: `{}` when ok, an error frame when
            # FAKE_SERVE_RESUME says error. The step waits for it before the
            # prompt goes.
            rid=${line#*'"id":'}
            rid=${rid%%,*}
            case "$rid" in ''|*[!0-9]*) rid=1 ;; esac
            case "${FAKE_SERVE_RESUME:-ok}" in
                error)
                    emit "{\"jsonrpc\":\"2.0\",\"id\":${rid},\"error\":{\"code\":-32603,\"message\":\"fake resume boom\"}}"
                    ;;
                *)
                    emit "{\"jsonrpc\":\"2.0\",\"id\":${rid},\"result\":{}}"
                    ;;
            esac
            ;;
        *'"method":"session/prompt"'*)
            pid=${line#*'"id":'}
            pid=${pid%%,*}
            case "$pid" in ''|*[!0-9]*) pid=2 ;; esac
            # The receipt goes out before the turn runs, as the real server does.
            emit "{\"jsonrpc\":\"2.0\",\"id\":${pid},\"result\":{\"messageId\":\"fake\"}}"
            # The prompt text as it arrived, JSON escapes kept: from
            # `"text":"` to the closing `"}]}}` of the content blocks.
            prompt=$(printf '%s' "$line" | sed -e 's/^.*"text":"//' -e 's/"}]}}$//')
            case "$mode" in
                complete)
                    turn_frames "done" "$end_completed"
                    ;;
                approval)
                    emit '{"jsonrpc":"2.0","id":99,"method":"approval/request","params":{"sessionId":"fake","toolName":"bash","callId":"fake-call","reason":"fake","arguments":{}}}'
                    # One stdin line: the client's result for id 99.
                    answer=""
                    IFS= read -r answer || answer=""
                    case "$answer" in
                        *'"id":99'*'"result"'*) ;;
                        *)
                            echo "fake serve: no approval answer" >&2
                            exit 1
                            ;;
                    esac
                    turn_frames "done after approval" "$end_completed"
                    ;;
                error)
                    turn_frames "done" "$end_error"
                    ;;
                slow)
                    sleep 30
                    turn_frames "done" "$end_completed"
                    ;;
                answer)
                    if [ -n "${FAKE_SERVE_ANSWER:-}" ]; then
                        text="$FAKE_SERVE_ANSWER"
                    else
                        text='{"answer":"no change needed"}'
                    fi
                    turn_frames "$(escape "$text")" "$end_completed"
                    ;;
                text)
                    # Every prompt answers plain text, no JSON. The counter
                    # file tells the replies apart: the first answers
                    # FAKE_SERVE_TEXT_FIRST, the later ones
                    # FAKE_SERVE_TEXT_SECOND.
                    state="${FAKE_SERVE_STATE:-}"
                    [ -n "$state" ] || state=$(dirname "$cwd")
                    mkdir -p "$state"
                    count_file="$state/.fake-texts"
                    n=0
                    [ -f "$count_file" ] && n=$(cat "$count_file")
                    echo "$((n + 1))" >"$count_file"
                    if [ "$n" -eq 0 ]; then
                        text="${FAKE_SERVE_TEXT_FIRST:-first plain text}"
                    else
                        text="${FAKE_SERVE_TEXT_SECOND:-second plain text}"
                    fi
                    turn_frames "$(escape "$text")" "$end_completed"
                    ;;
                auto)
                    cover=no
                    case "$prompt" in
                        *COVERAGE*) cover=yes ;;
                    esac
                    planner=no
                    case "$prompt" in
                        *SCHEMA*)
                            case "$prompt" in
                                *GOAL*) planner=yes ;;
                            esac
                            ;;
                    esac
                    review=no
                    case "$prompt" in
                        "Another agent has just made"*) review=yes ;;
                    esac
                    ahead=no
                    case "$prompt" in
                        "Another agent is writing a piece of work right now"*|"Nobody has started this piece"*) ahead=yes ;;
                    esac
                    if [ "$ahead" = "yes" ]; then
                        # The work ahead: FAKE_SERVE_AHEAD steers it.
                        case "${FAKE_SERVE_AHEAD:-default}" in
                            approval)
                                emit '{"jsonrpc":"2.0","id":99,"method":"approval/request","params":{"sessionId":"fake","toolName":"bash","callId":"fake-call","reason":"fake","arguments":{}}}'
                                answer=""
                                IFS= read -r answer || answer=""
                                case "$answer" in
                                    *'"id":99'*'"result"'*) ;;
                                    *)
                                        echo "fake serve: no approval answer" >&2
                                        exit 1
                                        ;;
                                esac
                                turn_frames "done after approval" "$end_completed"
                                ;;
                            slow)
                                sleep 30
                                turn_frames "done" "$end_completed"
                                ;;
                            *)
                                # default: what a write or fix does in the
                                # copy — the first file of YOUR FILES, the
                                # words "ahead work" appended to it, and the
                                # commit, whose subject says the work ahead.
                                file=$(printf '%s' "$prompt" | sed -e 's/^.*YOUR FILES\\n//' -e 's/\\.*$//')
                                file="${file#- }"
                                printf '%s\n' "ahead work" >>"$cwd/$file"
                                git -C "$cwd" add -A
                                git -C "$cwd" commit -qm "ahead work"
                                turn_frames "done" "$end_completed"
                                ;;
                        esac
                    elif [ "$cover" = "yes" ]; then
                        # The coverage check of go: the counter file tells
                        # the answers apart, as the plans do; the first
                        # answers FAKE_SERVE_COVER (default: nothing
                        # missing), the later ones FAKE_SERVE_COVER_SECOND
                        # (default: nothing missing).
                        state="${FAKE_SERVE_STATE:-}"
                        [ -n "$state" ] || state=$(dirname "$cwd")
                        mkdir -p "$state"
                        count_file="$state/.fake-covers"
                        n=0
                        [ -f "$count_file" ] && n=$(cat "$count_file")
                        echo "$((n + 1))" >"$count_file"
                        cover_default='{"missing":[]}'
                        if [ "$n" -eq 0 ]; then
                            text="${FAKE_SERVE_COVER-$cover_default}"
                        else
                            text="${FAKE_SERVE_COVER_SECOND-$cover_default}"
                        fi
                        turn_frames "$(escape "$text")" "$end_completed"
                    elif [ "$planner" = "yes" ]; then
                        # The counter file tells the plan replies apart, as
                        # the text mode does: the first answers
                        # FAKE_SERVE_PLAN (or the default plan), the later
                        # ones FAKE_SERVE_PLAN_SECOND (or the default plan).
                        state="${FAKE_SERVE_STATE:-}"
                        [ -n "$state" ] || state=$(dirname "$cwd")
                        mkdir -p "$state"
                        count_file="$state/.fake-plans"
                        n=0
                        [ -f "$count_file" ] && n=$(cat "$count_file")
                        echo "$((n + 1))" >"$count_file"
                        default='{"goal":"ship","tasks":[{"title":"one","request":"write a.txt","files":["a.txt"],"minutes":10,"review":true},{"title":"two","request":"write b.txt","files":["b.txt"],"minutes":10,"review":true}]}'
                        if [ "$n" -eq 0 ]; then
                            if [ -n "${FAKE_SERVE_PLAN:-}" ]; then
                                text="$FAKE_SERVE_PLAN"
                            else
                                text="$default"
                            fi
                        elif [ -n "${FAKE_SERVE_PLAN_SECOND:-}" ]; then
                            text="$FAKE_SERVE_PLAN_SECOND"
                        else
                            text="$default"
                        fi
                        turn_frames "$(escape "$text")" "$end_completed"
                    elif [ "$review" = "yes" ]; then
                        # The counter file of the reviews, in the state folder.
                        state="${FAKE_SERVE_STATE:-}"
                        [ -n "$state" ] || state=$(dirname "$cwd")
                        mkdir -p "$state"
                        count_file="$state/.fake-reviews"
                        n=0
                        [ -f "$count_file" ] && n=$(cat "$count_file")
                        if [ "$n" -eq 0 ]; then
                            text='TRIED:\n- the request => MISSING\nFAULTS: 1'
                        else
                            text='TRIED:\n- the request => a.txt:1\nFAULTS: none'
                        fi
                        echo "$((n + 1))" >"$count_file"
                        turn_frames "$text" "$end_completed"
                    else
                        # A write or fix: the first file of the YOUR FILES
                        # part, the word fake appended to it, and the commit.
                        # FAKE_SERVE_WRITE_ENDS is a comma-separated list, one
                        # word per write in order — the last repeats; a word
                        # all, part or nothing ends the answer with that
                        # "AHEAD:" line, any other word leaves the answer as
                        # it is. The counter file is in FAKE_SERVE_STATE.
                        if [ -n "${FAKE_SERVE_WRITE_SLOW:-}" ]; then
                            sleep 5
                        fi
                        file=$(printf '%s' "$prompt" | sed -e 's/^.*YOUR FILES\\n//' -e 's/\\.*$//')
                        file="${file#- }"
                        printf '%s\n' "fake" >>"$cwd/$file"
                        git -C "$cwd" add -A
                        git -C "$cwd" commit -qm fake
                        text="done"
                        if [ -n "${FAKE_SERVE_WRITE_ENDS:-}" ]; then
                            state="${FAKE_SERVE_STATE:-}"
                            [ -n "$state" ] || state=$(dirname "$cwd")
                            mkdir -p "$state"
                            count_file="$state/.fake-write-ends"
                            n=0
                            [ -f "$count_file" ] && n=$(cat "$count_file")
                            echo "$((n + 1))" >"$count_file"
                            word=$(printf '%s' "$FAKE_SERVE_WRITE_ENDS" | cut -d, -f$((n + 1)))
                            if [ -z "$word" ]; then
                                word=$(printf '%s' "$FAKE_SERVE_WRITE_ENDS" | rev | cut -d, -f1 | rev)
                            fi
                            case "$word" in
                                all|part|nothing) text="done
AHEAD: $word" ;;
                            esac
                        fi
                        turn_frames "$(escape "$text")" "$end_completed"
                    fi
                    ;;
                *)
                    echo "fake serve: unknown mode $mode" >&2
                    exit 2
                    ;;
            esac
            ;;
    esac
done