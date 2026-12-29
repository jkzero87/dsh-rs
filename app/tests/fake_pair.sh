#!/bin/sh
# fake_pair — the fake dsh-pair the app's Two agents tests use, never a
# model. argv: plan --repo DIR GOAL  |  run --repo DIR
# plan writes planning.json (planning, then ready) and plan.json into
# $HOME/dsh-pair-home; run writes run.json {"started_at_ms":..., "pid":...,
# "plan":{...}} into the same home and sleeps a moment, so a test can Stop
# it. The app spawns the child with HOME set to the parent of the pair
# home, so a test's temp folder as home is the temp folder/dsh-pair-home.
set -u

# die mode: when the script's name carries "die" it prints one line of
# error and exits 1 at once, writing nothing — the child that ends before
# it writes its file. Before the subcommand parse.
case "$(basename "$0")" in
    *die*)
        echo "boom" >&2
        exit 1
        ;;
esac

sub="${1:-}"
[ $# -gt 0 ] && shift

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

home="$HOME/dsh-pair-home"
mkdir -p "$home" || exit 1

# The clock of the machine, in milliseconds — enough for a fake.
now_ms() {
    echo "$(( $(date +%s) * 1000 ))"
}

case "$sub" in
plan)
    # planning first, then the plan and ready.
    printf '{"state": "planning", "started_at_ms": %s, "pid": %s, "goal": "%s", "error": null}\n' \
        "$(now_ms)" "$$" "$goal" >"$home/planning.json"
    sleep 1
    printf '{"goal": "%s", "tasks": [{"title": "one", "request": "r", "files": ["a.txt"], "needs": [], "minutes": 1, "review": false, "gives": "a.txt", "proves": null}, {"title": "two", "request": "r", "files": ["b.txt"], "needs": [0], "minutes": 1, "review": true, "gives": "b.txt", "proves": 0}]}\n' \
        "$goal" >"$home/plan.json"
    printf '{"state": "ready", "started_at_ms": %s, "pid": %s, "goal": "%s", "error": null}\n' \
        "$(now_ms)" "$$" "$goal" >"$home/planning.json"
    ;;
run)
    printf '{"started_at_ms": %s, "pid": %s, "plan": {"goal": "ship", "tasks": [{"title": "one"}, {"title": "two"}]}}\n' \
        "$(now_ms)" "$$" >"$home/run.json"
    # A moment — long enough for a test to read run.json and Stop it.
    sleep 30
    ;;
*)
    echo "usage: fake_pair.sh plan --repo DIR GOAL | run --repo DIR" >&2
    exit 2
    ;;
esac