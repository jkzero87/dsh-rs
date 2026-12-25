#!/usr/bin/env python3
"""The trial of --think-stop: the first 10 real sessions with it against the 20 before.

Reads the session logs and the server's logs, never writes. The trial starts
with the first server log (~/logs/qwen4_rust_*.log) that says "think-stop on";
--since gives another start. A real session has a person's task (no delegated
one) and 10 model replies or more, and ran whole on one side of the start.

  time/step   seconds of model time per reply (step/start to assistant/message)
  thought     characters of reasoning per reply
  closed      thoughts closed early (they have the wrap text), per 100 replies;
              before the trial only the 16K budget closes one
  failed      share of the tool calls whose result is an error, or a command that
              ends with an exit code other than 0
  edits bad   share of the edit and write calls that fail or repeat: the same
              file and the same old text (or the same new file) as one before
  more turns  messages of the person after the first, per session. Not a count
              of corrections: read them (--turns prints them) and count by hand

The rule (RESULTS.md): when `failed` or `edits bad` grows by more than a fifth,
the default becomes --think-stop off.

Usage: python3 tools/think_trial.py [--since YYYY-MM-DDTHH:MM] [--turns] [--root DIR] [--logs DIR]
"""
import argparse
import collections
import datetime
import glob
import json
import os
import re

EXIT = re.compile(r"exit code: [1-9]\d*\W*$")
WRAP = "I have thought about this long enough; time to give my answer."
WITH, BEFORE, LEAST_STEPS, GROWTH = 10, 20, 10, 1.2


def start_of_trial(logs):
    for path in sorted(glob.glob(os.path.join(logs, "qwen4_rust_*.log"))):
        stamp = re.search(r"(\d{8}_\d{6})\.log$", path)
        with open(path, encoding="utf-8", errors="replace") as log:
            if stamp and any(line.startswith("engine-server: think-stop on") for line in log):
                return datetime.datetime.strptime(stamp[1], "%Y%m%d_%H%M%S").timestamp()
    return None


def scan(path):
    s = collections.Counter()
    s.update(steps=0)
    turns, edits, writing = [], set(), set()
    start, first, last, delegated = None, None, None, False
    for line in open(path, encoding="utf-8", errors="replace"):
        try:
            event = json.loads(line)
        except ValueError:
            continue
        kind, data = event["type"], event.get("data") or {}
        if kind == "session":
            first, delegated = event["createdAt"] / 1000, event.get("delegationDepth", 0) > 0
        elif kind == "step/start":
            start = event["time"]
        elif kind == "user/message":
            if (data.get("source") or {}).get("kind", data.get("kind", "user")) == "user":
                turns.append("\n".join(b.get("text", "") for b in data.get("content") or [] if isinstance(b, dict)))
        elif kind == "assistant/message":
            last = event["time"] / 1000
            s["steps"] += 1
            s["ms"] += event["time"] - (start if start is not None else event["time"])
            thought = "".join(b.get("text") or "" for b in data["message"].get("content") or []
                              if b.get("type") == "reasoning")
            s["thought"] += len(thought)
            s["closed"] += WRAP in thought
        elif kind == "tool/call" and data.get("name") in ("edit", "write"):
            s["edits"] += 1
            writing.add(data.get("callId"))
            try:
                args = json.loads(data["arguments"])
                key = (args.get("file_path"), args.get("old_string", args.get("content")))
            except (ValueError, AttributeError):
                continue
            if key in edits:
                s["bad"] += 1
                writing.discard(data.get("callId"))  # counted: do not count its failure too
            edits.add(key)
        elif kind == "tool/result":
            message = data["message"]
            s["calls"] += 1
            text = "\n".join(b.get("text") or "" for b in message.get("content") or [] if isinstance(b, dict))
            if message.get("isError") or EXIT.search(text[-60:]):
                s["failed"] += 1
                s["bad"] += message.get("toolCallId") in writing
    return path, first, last, delegated, s, turns


def row(name, sessions):
    t = collections.Counter()
    for _, _, _, _, s, turns in sessions:
        t.update(s)
        t["turns"] += max(0, len(turns) - 1)
    steps = max(1, t["steps"])
    failed, bad = t["failed"] / max(1, t["calls"]), t["bad"] / max(1, t["edits"])
    print(f"{name:8} {len(sessions):8} {t['steps']:6} {t['ms'] / 1000 / steps:9.2f}s {t['thought'] / steps:8.0f} "
          f"{100 * t['closed'] / steps:7.1f} {failed:7.1%} {t['failed']:5}/{t['calls']:<5} {bad:9.1%} {t['bad']:4}/{t['edits']:<4} {t['turns'] / max(1, len(sessions)):10.1f}")
    return failed, bad


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--since")
    ap.add_argument("--turns", action="store_true")
    ap.add_argument("--root", default=os.path.expanduser("~/.local/share/dsh-rs/sessions"))
    ap.add_argument("--logs", default=os.path.expanduser("~/logs"))
    args = ap.parse_args()
    since = datetime.datetime.fromisoformat(args.since).timestamp() if args.since else start_of_trial(args.logs)
    sessions = [scan(p) for p in glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl"))]
    real = sorted((x for x in sessions if x[1] and x[2] and not x[3] and x[4]["steps"] >= LEAST_STEPS),
                  key=lambda x: x[1])
    cut = since if since is not None else float("inf")
    before = [x for x in real if x[2] < cut][-BEFORE:]
    after = [x for x in real if x[1] >= cut][:WITH]
    print("the trial starts " + (datetime.datetime.fromtimestamp(since).isoformat(" ", "minutes") if since is not None
                                 else "when a server log says 'think-stop on': none does yet"))
    print(f"{'':8} sessions  steps  time/step  thought  closed  failed              edits bad           more turns")
    old = row("before", before)
    new = row("with", after)
    if len(after) < WITH:
        print(f"no verdict yet: {len(after)} of {WITH} real sessions")
    else:
        grown = [name for name, a, b in zip(("failed", "edits bad"), old, new) if b > a * GROWTH]
        print(f"{' and '.join(grown)} grew by more than a fifth: the default becomes --think-stop off" if grown
              else "failures did not grow by more than a fifth: it stays on, if the corrected tasks agree")
    if args.turns:
        for name, group in (("before", before), ("with", after)):
            for path, _, _, _, _, turns in group:
                for text in turns[1:]:
                    print(f"{name} {os.path.basename(os.path.dirname(path))[:16]}: {' '.join(text.split())[:200]}")


if __name__ == "__main__":
    main()
