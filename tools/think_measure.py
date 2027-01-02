#!/usr/bin/env python3
"""One row per session: how much the model thinks, to compare a setting on against off.

Reads the session logs (~/.local/share/dsh-rs/sessions) and the engine logs
(~/logs/qwen4_*.log), never writes. Usage:

  python3 tools/think_measure.py [--since "YYYY-MM-DD HH:MM"] [SESSION_ID_PREFIX ...]

Without arguments: the last 10 sessions. --since keeps the sessions that start
at or after it (local time); a prefix keeps the sessions whose id (the uuid
part) starts with it. --root and --logs move the two directories, for tests.

The row, one line per session, sorted by start time:
  start   id       the session start (local) and the first 8 characters of its id
  steps   outTok   model replies (assistant/message) and their usage.outputTokens
  thinkCh argsCh   characters of reasoning, characters of tool-call arguments,
  r/a             and reasoning divided by arguments
  hes/1k          hesitation words per 1,000 words of reasoning: actually, hmm,
                   wait, but, maybe, alternatively, reconsider, rethink, revisit,
                   in any case
  ms/win  dr/win   ms per window and drafts proposed per window, from the
                   "e5: stop prompt" and "e5: length prompt" lines of the engine
                   log that served the session
  bias             the word-bias state of that engine log: on, off, or - when
                   the log does not say

After the table, a summary: one line for the sessions with word-bias "on" and
one for the rest ("off" and "-" together), each with the number of sessions
and the medians of r/a, hes/1k, ms/win and dr/win ("-" values skipped), over
the sessions with steps >= --min-steps and argsCh >= --min-args; "too few"
marks a group with fewer than 3 sessions. --selftest runs the in-memory test
of the medians and the summary and exits.

Those e5 lines have no time and no session id, so the log is matched to the
session by prompt and token counts: a reply of the session (prompt =
usage.cacheReadTokens + usage.inputTokens, output = usage.outputTokens) is a
chain of e5 lines of one log: the first line's prompt equals the reply's
prompt; each next line's prompt equals the running prompt plus the tokens made
plus a gap, the gap only when a think-stop, budget or "ended while thinking"
line sits between the two lines (the wrap text it injects); the chain ends at
a stop line whose total equals the reply's output. A reply with 0 output tokens
made no request of its own and is skipped. When any reply has no chain, more
than one chain, or the chains come from logs that disagree on the word-bias
state, ms/win, dr/win and bias are "-" and nothing is guessed.
"""

import argparse
import datetime
import glob
import json
import os
import re
import sys

SESSIONS_DIR = os.path.expanduser("~/.local/share/dsh-rs/sessions")
LOGS_DIR = os.path.expanduser("~/logs")
LAST = 10  # sessions with no arguments
MAX_GAP = 64  # tokens a wrap text can inject between two slices of one reply

# e5: stop|length prompt P = R reused + N read in X ms, T tokens in Y ms (Z tok/s),
# drafts A/O in W windows, grammar redraws ..., snapshots ...
E5 = re.compile(r"e5: (stop|length) prompt (\d+) = (\d+) reused \+ (\d+) read in [\d.]+ ms, "
                r"(\d+) tokens in ([\d.]+) ms \([\d.]+ tok/s\), drafts (\d+)/(\d+) in (\d+) windows")
# engine-server lines that inject text into the reply between two slices
MARK = re.compile(r"engine-server: (?:think-stop closed a thought|thinking budget reached|"
                  r"the model ended while thinking)")
BIAS_ON = re.compile(r"engine-server: word-bias: \d+ words")
BIAS_OFF = re.compile(r"engine-server: word-bias off")

HESITATION = re.compile(r"\b(?:actually|hmm|wait|but|maybe|alternatively|reconsider|rethink|revisit)\b"
                        r"|\bin any case\b", re.IGNORECASE)


def log_key(path):
    m = re.search(r"(\d{8}_\d{6})", path)
    return (m.group(1) if m else "", path)


def load_logs(logs_dir):
    """[(path, entries, markers, bias, byprompt)] in file order; entries are
    (lineno, kind, prompt, tokens, ms, proposed, windows)."""
    logs = []
    for path in sorted(glob.glob(os.path.join(logs_dir, "qwen4_*.log")), key=log_key):
        entries, markers, bias = [], [], None
        with open(path, encoding="utf-8", errors="replace") as f:
            for lineno, line in enumerate(f, 1):
                m = E5.search(line)
                if m:
                    entries.append((lineno, m.group(1), int(m.group(2)), int(m.group(5)),
                                    float(m.group(6)), int(m.group(8)), int(m.group(9))))
                elif MARK.search(line):
                    markers.append(lineno)
                elif BIAS_OFF.search(line):
                    bias = "off"
                elif BIAS_ON.search(line):
                    bias = "on"
        byprompt = {}
        for k, e in enumerate(entries):
            byprompt.setdefault(e[2], []).append(k)
        logs.append((path, entries, markers, bias, byprompt))
    return logs


def chains_for(prompt, out, logs):
    """Completed chains [(log index, [entry indices])] for one reply."""
    found = []
    for li, (_path, entries, markers, _bias, byprompt) in enumerate(logs):
        for k in byprompt.get(prompt, []):
            stack = [(k, entries[k][3], entries[k][2] + entries[k][3], [k], entries[k][1])]
            while stack:
                j, made, pos, chain, last_kind = stack.pop()
                if made == out:
                    if last_kind == "stop":
                        found.append((li, chain))
                    continue
                if made > out or len(chain) > 300:
                    continue
                taken = 0
                for jj in range(j + 1, len(entries)):
                    p2 = entries[jj][2]
                    if p2 < pos:
                        continue
                    gap = p2 - pos
                    if gap > MAX_GAP:
                        break
                    if gap > 0 and not any(entries[j][0] < mk < entries[jj][0] for mk in markers):
                        continue
                    stack.append((jj, made + gap + entries[jj][3], p2 + entries[jj][3],
                                  chain + [jj], entries[jj][1]))
                    taken += 1
                    if taken >= 3:
                        break
    return found


def scan_session(path):
    """(start ms, id, steps, out, think, args, reasoning text, [(prompt, out)])."""
    start, sid, steps, out, think, args = None, None, 0, 0, 0, 0
    thoughts, pairs = [], []
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            try:
                event = json.loads(line)
            except ValueError:
                continue
            kind = event.get("type")
            if kind == "session" and start is None:
                start = event.get("createdAt")
                sid = event.get("id") or os.path.basename(os.path.dirname(path))
            elif kind == "assistant/message":
                data = event.get("data") or {}
                usage = data.get("usage") or {}
                o = usage.get("outputTokens") or 0
                steps += 1
                out += o
                pairs.append(((usage.get("cacheReadTokens") or 0) + (usage.get("inputTokens") or 0), o))
                for part in (data.get("message") or {}).get("content") or []:
                    if part.get("type") == "reasoning":
                        text = part.get("text") or ""
                        think += len(text)
                        thoughts.append(text)
                    elif part.get("type") == "tool-call":
                        args += len(part.get("arguments") or "")
    return start, sid, steps, out, think, args, "\n".join(thoughts), pairs


def measure(path, logs):
    start, sid, steps, out, think, args, reasoning, pairs = scan_session(path)
    if start is None:
        return None
    uuid = sid[len("session-"):] if sid.startswith("session-") else (sid or "")
    # log matching: ms per window and drafts proposed per window
    ms = drafts = windows = 0.0
    bias_logs = set()
    matched = True
    for prompt, o in pairs:
        if o == 0:
            continue  # no tokens made: no engine line of its own
        found = chains_for(prompt, o, logs)
        if len(found) != 1:
            matched = False
            break
        for li, chain in found:
            _path, entries = logs[li][0], logs[li][1]
            for k in chain:
                _ln, _kind, _p, _t, ms_k, prop_k, win_k = entries[k]
                ms += ms_k
                drafts += prop_k
                windows += win_k
            bias_logs.add(li)
    states = {logs[li][3] for li in bias_logs}
    bias = states.pop() if len(states) == 1 and None not in states else "-"
    if not matched or windows == 0:
        ms_s = dr_s = bias = "-"
    else:
        ms_s, dr_s = f"{ms / windows:.1f}", f"{drafts / windows:.1f}"
    words = len(reasoning.split())
    hes = "-" if steps == 0 or words == 0 else f"{len(HESITATION.findall(reasoning)) / words * 1000:.1f}"
    return (datetime.datetime.fromtimestamp(start / 1000).strftime("%Y-%m-%d %H:%M"),
            uuid[:8], steps, out, think, args,
            "-" if args == 0 else f"{think / args:.2f}", hes, ms_s, dr_s, bias)


def median(values):
    """Median of a list of floats, sorted in place; None when empty."""
    if not values:
        return None
    values.sort()
    n = len(values)
    return values[n // 2] if n % 2 else (values[n // 2 - 1] + values[n // 2]) / 2


SUMMARY_COLS = ((6, "r/a", 2), (7, "hes/1k", 1), (8, "ms/win", 1), (9, "dr/win", 1))


def summary_lines(rows, min_steps, min_args):
    """One line per word-bias group ("on", then the rest) over the rows with
    steps >= min_steps and argsCh >= min_args; "-" medians are skipped."""
    groups = {"on": [], "off/-": []}
    for r in rows:
        if r[2] >= min_steps and r[5] >= min_args:
            groups["on" if r[10] == "on" else "off/-"].append(r)
    lines = []
    for label in ("on", "off/-"):
        grp = groups[label]
        parts = []
        for col, name, digits in SUMMARY_COLS:
            med = median([float(r[col]) for r in grp if r[col] != "-"])
            parts.append(f"{name} {'-' if med is None else format(med, f'.{digits}f')}")
        n = len(grp)
        line = f"  {label} {n} session{'' if n == 1 else 's'}  " + "  ".join(parts)
        if n < 3:
            line += "  too few"
        lines.append(line)
    return lines


def selftest():
    """Medians, grouping, filtering and "too few" on made-up rows, in memory."""
    def row(steps, argsCh, ra, hes, ms, dr, bias):
        return ("2027-01-01 10:00", "abcd1234", steps, 0, 0, argsCh, ra, hes, ms, dr, bias)

    assert median([1.0, 3.0]) == 2.0
    assert median([5.0, 1.0, 3.0]) == 3.0
    assert median([]) is None
    rows = [
        row(20, 20000, "2.00", "5.0", "100.0", "1.0", "on"),
        row(30, 25000, "4.00", "-", "300.0", "2.0", "on"),
        row(25, 30000, "6.00", "7.0", "-", "3.0", "on"),
        row(10, 20000, "9.99", "9.9", "9.9", "9.9", "on"),    # steps below the limit
        row(20, 19999, "8.88", "8.8", "8.8", "8.8", "off"),   # argsCh below the limit
        row(20, 20000, "1.00", "1.0", "10.0", "1.0", "off"),
    ]
    lines = summary_lines(rows, 20, 20000)
    assert lines[0] == "  on 3 sessions  r/a 4.00  hes/1k 6.0  ms/win 200.0  dr/win 2.0", lines[0]
    assert lines[1] == ("  off/- 1 session  r/a 1.00  hes/1k 1.0  ms/win 10.0  dr/win 1.0"
                        "  too few"), lines[1]
    print("selftest ok")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--since", help='keep sessions starting at or after "YYYY-MM-DD HH:MM" (local time)')
    ap.add_argument("--root", default=SESSIONS_DIR, help="sessions directory (default %(default)s)")
    ap.add_argument("--logs", default=LOGS_DIR, help="engine log directory (default %(default)s)")
    ap.add_argument("--min-steps", type=int, default=20, metavar="N",
                    help="the summary counts sessions with steps >= N (default %(default)s)")
    ap.add_argument("--min-args", type=int, default=20000, metavar="N",
                    help="the summary counts sessions with argsCh >= N (default %(default)s)")
    ap.add_argument("--selftest", action="store_true", help="run the in-memory summary test and exit")
    ap.add_argument("prefixes", nargs="*", metavar="SESSION_ID_PREFIX",
                    help="keep sessions whose id starts with one of these")
    args = ap.parse_args()
    if args.selftest:
        selftest()
        return
    since = None
    if args.since:
        for fmt in ("%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M"):
            try:
                since = datetime.datetime.strptime(args.since, fmt).timestamp() * 1000
                break
            except ValueError:
                continue
        if since is None:
            sys.exit(f"--since: {args.since} is not YYYY-MM-DD HH:MM")
    prefs = [p.lower() for p in args.prefixes]

    logs = load_logs(args.logs)
    rows = []
    for path in glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl")):
        try:
            with open(path, encoding="utf-8", errors="replace") as f:
                first = json.loads(f.readline())
        except ValueError:
            continue
        if first.get("type") != "session":
            continue
        start = first.get("createdAt")
        if start is None:
            continue
        if since is not None and start < since:
            continue
        sid = first.get("id") or os.path.basename(os.path.dirname(path))
        uuid = sid[len("session-"):] if sid.startswith("session-") else sid
        if prefs and not any(uuid.lower().startswith(p) for p in prefs):
            continue
        row = measure(path, logs)
        if row is not None:
            rows.append((start, row))
    if not args.since and not prefs:
        rows.sort(key=lambda x: x[0], reverse=True)
        rows = rows[:LAST]
    rows.sort(key=lambda x: x[0])

    header = ("start", "id", "steps", "outTok", "thinkCh", "argsCh", "r/a", "hes/1k", "ms/win", "dr/win", "bias")
    table = [header] + [row for _start, row in rows]
    widths = [max(len(str(r[c])) for r in table) for c in range(len(header))]
    for r in table:
        print("  ".join(str(v).rjust(w) if i not in (0, 1, len(header) - 1) else str(v).ljust(w)
                        for i, (v, w) in enumerate(zip(r, widths))))
    print(f"summary (sessions with steps >= {args.min_steps} and argsCh >= {args.min_args})")
    for line in summary_lines([row for _start, row in rows], args.min_steps, args.min_args):
        print(line)


if __name__ == "__main__":
    main()