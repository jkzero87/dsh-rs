#!/bin/sh
# fake_agent — the fake agent the dsh-pair tests use, never a model.
# argv: exec --cwd DIR --effort high --base-url URL [--max-steps N] TASK,
# TASK is the last argument. Behavior by URL substring, in this order:
# plan-once-bad, plan-fenced, plan, fault-write, review-fault, review-bad,
# fail, slow, leaves, write-once, write; any other URL prints the TASK text.
set -u

[ "${1:-}" = "exec" ] || {
    echo "usage: exec --cwd DIR --effort high --base-url URL [--max-steps N] TASK" >&2
    exit 2
}
shift

cwd=""
url=""
task=""
while [ $# -gt 0 ]; do
    case "$1" in
        --cwd)
            cwd="${2:-}"
            shift 2
            ;;
        --effort)
            shift 2
            ;;
        --base-url)
            url="${2:-}"
            shift 2
            ;;
        --max-steps)
            shift 2
            ;;
        *)
            task="$1"
            shift
            ;;
    esac
done

PLAN='{"goal": "ship", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "minutes": 1, "review": false}, {"title": "two", "request": "r", "files": ["b.txt"], "minutes": 1, "review": false}]}'

case "$url" in
*plan-once-bad*)
    count_file="$cwd/.fake-count"
    n=$(cat "$count_file" 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" >"$count_file"
    # The prompt of this call, so a test can read what the loop sent back.
    printf '%s\n@@@\n' "$task" >>"$cwd/.fake-prompts"
    if [ "$n" -eq 1 ]; then
        printf '{\n'
    else
        printf '%s\n' "$PLAN"
    fi
    ;;
*plan-fenced*)
    # The plan inside a fence, with words around it: the program must take
    # from the first { to the last } of the answer.
    printf 'Here is the plan:\n```json\n%s\n```\nHope it helps.\n' "$PLAN"
    ;;
*plan*)
    printf '%s\n' "$PLAN"
    ;;
*fault-write*)
    # Writes like write, and a review prompt — the one that starts with
    # "Another agent has just made" — gets a fault verdict. The same URL
    # writes and reviews with a fault, so a test never depends on which
    # agent wins the write of a task.
    case "$task" in
        "Another agent has just made"*)
            printf '%s\n' '- fake fault' 'FAULTS: 1'
            ;;
        *)
            file=$(printf '%s\n' "$task" | sed -n '/^YOUR FILES$/,/^Change only/s/^- //p' | head -n1)
            [ -n "$file" ] || file="fake.txt"
            printf 'fake\n' >>"$cwd/$file"
            git -C "$cwd" add -A
            git -C "$cwd" commit -qm fake
            ;;
    esac
    exit 0
    ;;
*review-fault*)
    printf '%s\n' '- fake fault' 'FAULTS: 1'
    ;;
*review-bad*)
    printf 'all clean\n'
    ;;
*fail*)
    echo "boom" >&2
    exit 3
    ;;
*slow*)
    # In its own line of the same process group: the group kill of the step
    # kills it too, so SLOW_DONE never appears.
    cd "$cwd" && sh -c 'sleep 2; touch SLOW_DONE' &
    sleep 10
    exit 0
    ;;
*leaves*)
    # A background process that outlives the agent: it holds the pipes, so
    # the readers would end only when the group kill of the step takes it.
    cd "$cwd" && sleep 30 &
    printf 'done\n'
    exit 0
    ;;
*write-once*)
    # The first call writes and commits like write; every later call fails.
    # A run that uses it stops after the first commit of the agent.
    count_file="$cwd/.fake-count"
    n=$(cat "$count_file" 2>/dev/null || echo 0)
    n=$((n + 1))
    echo "$n" >"$count_file"
    if [ "$n" -eq 1 ]; then
        file=$(printf '%s\n' "$task" | sed -n '/^YOUR FILES$/,/^Change only/s/^- //p' | head -n1)
        [ -n "$file" ] || file="fake.txt"
        printf 'fake\n' >>"$cwd/$file"
        git -C "$cwd" add -A
        git -C "$cwd" commit -qm fake
        exit 0
    fi
    echo "boom" >&2
    exit 3
    ;;
*write*)
    # The file of the task, the first of the YOUR FILES list of the brief:
    # each task changes its own file, so the two agents never collide at the
    # join. The fallback is fake.txt, for a task with no files list.
    file=$(printf '%s\n' "$task" | sed -n '/^YOUR FILES$/,/^Change only/s/^- //p' | head -n1)
    [ -n "$file" ] || file="fake.txt"
    printf 'fake\n' >>"$cwd/$file"
    git -C "$cwd" add -A
    git -C "$cwd" commit -qm fake
    exit 0
    ;;
*)
    printf '%s\n' "$task"
    ;;
esac