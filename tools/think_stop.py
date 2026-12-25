#!/usr/bin/env python3
"""Compares when to close a long thought, over real session logs. No model runs.

For every reply with more than 6,000 characters of reasoning each policy gives a
cut point or none. The logs are only read.

Policies (none cuts before 6,000 characters):
  A  a plain cap by length
  B  a count of the doubt phrases (wait, actually, hmm, let me reconsider ...)
  C  novelty: the share of a window's word n-grams that the reasoning before it
     does not have; cut at the end of the k-th poor window in a row
  D  C, and a window is poor only when it also has d doubt phrases

A window is W words. n = 1 counts words, n = 3 counts runs of three words.

Scores:
  saved  model time saved: the reply's time (step/start to assistant/message)
         times the characters of reasoning after the cut over all the
         characters of the reply; the share is of the time of ALL replies
  LOSS   share of the cut replies whose action or answer uses a name, path,
         hash or number that the reasoning has only after the cut and that is
         nowhere earlier, neither in the reasoning nor in the conversation
  code   for the cut replies that write code (edit, write): the share whose new
         text has an identifier that is new in the same sense, and the mean
         number of such identifiers. The new text counts here and not in LOSS;
         the path and the old text of an edit count in LOSS

  length the control: the share of the cuts that length alone explains. The same
         policy runs on texts that keep adding: the openings (1,500 characters)
         of 40 different thoughts of one session, 60,000 characters on one
         subject that do not go round. Every real thought is compared with such
         texts at its own length. A cap scores 100%: it measures nothing else

Two limits: a LOSS of 10% or less and 8% of the model time or more. Of the
policies inside both the winner is the one with the lowest `length`. `most time
saved` is the one that saves the most inside the LOSS limit: LOSS cannot choose,
because few answers use a name that only their reasoning has (the first lines
print how many would be lost if the whole thought were cut).

A plain word of the answer is not a name: a name has a digit, an underscore, a
capital inside, `::`, a dot between words or stands in backticks. A number has
two digits or more. In new code every identifier of four letters or more counts.

Limits: a loss is a name the model could still have found by itself after the
cut, and a cut can change a decision without losing a name. What a prune had
taken from the context still counts as "in the conversation".

Usage: python3 tools/think_stop.py [-n 150] [--root DIR] [--until YYYY-MM-DDTHH:MM]
                                   [--all] [--split] [--read POLICY [--seed 1]]
  --all    every row of the grid, not the best of each family
  --split  choose on the older half of the sessions, score on the newer half
  --read   ten random cuts of POLICY (a name from the table), the text around each
"""
import argparse
import bisect
import collections
import datetime
import glob
import json
import multiprocessing
import os
import random
import re

FLOOR = 6000
LIMIT_LOSS = 0.10
OPENING, OPENINGS = 1500, 40
LEAST_SAVED = 0.08
DOUBT = re.compile(
    r"\b(?:wait|actually|hmm+|hold on|let me (?:reconsider|re-?think|re-?check|re-?read|think again|double[- ]check)"
    r"|on second thought|alternatively|scratch that|but then again)\b", re.I)
WORD = re.compile(r"\w+")
ATOM = re.compile(r"[A-Za-z0-9_~./:-]*[A-Za-z0-9_]")
TICKS = re.compile(r"`([^`\n]{2,80})`")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]{3,}")
NAMELIKE = re.compile(r"\d|_|::|/|[a-z][A-Z]|\w\.\w")
CODE_KEYS = {"new_string", "content"}
WINDOWS = (100, 200, 300)
NGRAMS = (1, 2, 3, 4)
LOW = {1: (.10, .15, .20, .25, .30, .35), 2: (.30, .40, .50, .60, .65, .70),
       3: (.50, .60, .70, .75, .80, .85), 4: (.60, .70, .80, .85, .90)}


def names(text):
    """The names, paths, hashes and numbers of a text."""
    found = set()
    for raw in ATOM.findall(text):
        atom = raw.strip(".:-/~") if not raw.startswith(("/", "~/")) else raw.rstrip(".:-/")
        if len(atom) >= 2 and NAMELIKE.search(atom):
            found.add(atom)
    for inside in TICKS.findall(text):
        found.update(w for w in IDENT.findall(inside))
    return found


def parts(message):
    """The reasoning, what the reply does or says, the new code, and its size."""
    reasoning, says, code, size, writes = "", [], [], 0, False
    for block in message.get("content") or []:
        kind = block.get("type")
        if kind == "reasoning":
            reasoning += block.get("text") or ""
        elif kind == "text":
            says.append(block.get("text") or "")
        elif kind == "tool-call":
            raw = block.get("arguments") or ""
            size += len(raw)
            try:
                args = json.loads(raw)
            except ValueError:
                args = None
            if not isinstance(args, dict):
                says.append(raw)
                continue
            wrote = block.get("name") in ("edit", "write", "multi_edit")
            writes |= wrote
            for key, value in args.items():
                text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
                (code if wrote and key in CODE_KEYS else says).append(text)
    size += len(reasoning) + sum(len(b.get("text") or "") for b in message.get("content") or []
                                 if b.get("type") == "text")
    return reasoning, "\n".join(says), "\n".join(code), size, writes


def text_of(value, out):
    if isinstance(value, str):
        out.append(value)
    elif isinstance(value, dict):
        for inner in value.values():
            text_of(inner, out)
    elif isinstance(value, list):
        for inner in value:
            text_of(inner, out)


def bounded(name):
    return re.compile(r"(?<![A-Za-z0-9_])" + re.escape(name) + r"(?![A-Za-z0-9_])")


def news(wanted, reasoning, before):
    """Where the reasoning first has each name the conversation does not have."""
    ends = []
    for name in wanted:
        if name not in reasoning:
            continue
        pattern = bounded(name)
        match = pattern.search(reasoning)
        if match and not (name in before and pattern.search(before)):
            ends.append((match.end(), name))
    return sorted(ends)


def series(reasoning):
    """Per window size: the windows' ends, doubts, and novelty per n."""
    found = [(m.group().lower(), m.end()) for m in WORD.finditer(reasoning)]
    words, ends = [w for w, _ in found], [e for _, e in found]
    doubts = [m.end() for m in DOUBT.finditer(reasoning)]
    out = {}
    for size in WINDOWS:
        stops = list(range(size, len(words) + 1, size))
        at = [ends[s - 1] for s in stops]
        count, last = [], 0
        for e in at:
            here = bisect.bisect_right(doubts, e)
            count.append(here - last)
            last = here
        novelty = {}
        for n in NGRAMS:
            seen, shares = set(), []
            for s in stops:
                grams = [tuple(words[i:i + n]) for i in range(max(0, s - size - n + 1), s - n + 1)]
                shares.append(sum(g not in seen for g in grams) / max(1, len(grams)))
                seen.update(grams)
            novelty[n] = shares
        out[size] = (at, count, novelty)
    return doubts, out


def scan(path):
    replies, total, openings, controls = [], collections.Counter(), [], []
    before, joined, effort, start = [], "", None, None
    for line in open(path, encoding="utf-8", errors="replace"):
        try:
            event = json.loads(line)
        except ValueError:
            continue
        kind, data = event["type"], event.get("data") or {}
        if kind == "step/start":
            start = event["time"]
        elif kind == "request/header":
            effort = data["header"]["config"].get("reasoningEffort")
            text_of(data, before)
        elif kind == "assistant/message":
            reasoning, says, code, size, writes = parts(data["message"])
            ms = event["time"] - (start if start is not None else event["time"])
            total[effort] += ms
            total[effort, "n"] += 1
            if len(reasoning) >= OPENING:
                openings.append(reasoning[:OPENING])
                if len(openings) == OPENINGS:
                    text = "\n\n".join(openings)
                    doubts, windows = series(text)
                    controls.append(dict(length=len(text), doubts=doubts, windows=windows))
                    del openings[:OPENINGS // 2]
            if len(reasoning) > FLOOR:
                joined = "\n".join([joined] + before)
                before = []
                doubts, windows = series(reasoning)
                replies.append(dict(
                    path=path, step=data.get("step"), turn=data.get("turn"), effort=effort, ms=ms,
                    size=size, length=len(reasoning), writes=writes, doubts=doubts, windows=windows,
                    lost=news(names(says), reasoning, joined),
                    code=news(set(IDENT.findall(code)), reasoning, joined) if writes else []))
            text_of(data["message"], before)
        elif kind in ("user/message", "tool/result", "compaction/summary"):
            text_of(data, before)
    return path, total, replies, controls


def grid():
    rows = [("A", f"cap {k}k", ("A", k * 1000)) for k in (8, 10, 12, 15, 20, 25, 30, 40, 50)]
    rows += [("B", f"doubts {k}", ("B", k)) for k in (15, 20, 30, 40, 60, 80, 100)]
    for size in WINDOWS:
        for n in NGRAMS:
            for low in LOW[n]:
                for run in (1, 2, 3, 4, 6):
                    name = f"w{size} n{n} <{low:.2f} x{run}"
                    rows.append(("C", name, ("C", size, n, low, run, 0)))
                    for d in (1, 2):
                        rows.append(("D", f"{name} d{d}", ("C", size, n, low, run, d)))
    return rows


def cut(reply, policy):
    """The cut point of a policy, or None."""
    if policy[0] == "A":
        at = max(FLOOR, policy[1])
    elif policy[0] == "B":
        if len(reply["doubts"]) < policy[1]:
            return None
        at = max(FLOOR, reply["doubts"][policy[1] - 1])
    else:
        _, size, n, low, need, d = policy
        ends, doubts, novelty = reply["windows"][size]
        run, at = 0, None
        for end, count, share in zip(ends, doubts, novelty[n]):
            run = run + 1 if share < low and count >= d else 0
            if run >= need and end >= FLOOR:
                at = end
                break
    return at if at is not None and at < reply["length"] else None


def score(replies, policy, total_ms):
    s = dict(cuts=0, saved=0.0, lost=0, writes=0, code=0, idents=0)
    for r in replies:
        at = cut(r, policy)
        if at is None:
            continue
        s["cuts"] += 1
        s["saved"] += r["ms"] * (r["length"] - at) / r["size"]
        s["lost"] += bool(r["lost"]) and r["lost"][-1][0] > at
        if r["writes"]:
            fresh = sum(end > at for end, _ in r["code"])
            s["writes"] += 1
            s["code"] += fresh > 0
            s["idents"] += fresh
    s["share"] = s["saved"] / max(1, total_ms)
    s["loss"] = s["lost"] / max(1, s["cuts"])
    return s


def by_length(replies, controls, policy, cuts):
    """The cuts the policy would make on texts that keep adding, per real cut."""
    points = sorted(at for at in (cut(c, policy) for c in controls) if at is not None)
    expected = sum(bisect.bisect_left(points, r["length"]) for r in replies) / max(1, len(controls))
    return min(1.0, expected / cuts) if cuts else 0.0


def inside(scored, family=None, least=LEAST_SAVED):
    """The policies inside both limits, the least explained by length first."""
    good = [x for x in scored if family in (None, x[1]) and x[0]["cuts"] and x[0]["loss"] <= LIMIT_LOSS
            and x[0]["share"] >= least]
    return sorted(good, key=lambda x: x[0]["length"])


def score_all(replies, controls, total_ms):
    out = []
    for family, name, policy in grid():
        s = score(replies, policy, total_ms)
        s["length"] = by_length(replies, controls, policy, s["cuts"])
        out.append((s, family, name, policy))
    return out


def show(label, name, policy, replies, totals, controls):
    cells = []
    for effort in ("low", "high", None):
        group = [r for r in replies if effort in (None, r["effort"])]
        ms = totals[effort] if effort else sum(v for k, v in totals.items() if isinstance(k, str))
        s = score(group, policy, ms)
        cells.append(f"{s['cuts']:4d} {s['share']:6.1%} {s['loss']:6.1%} {s['code']:3d}/{s['writes']:<3d}"
                     f"{s['idents'] / max(1, s['writes']):5.1f}")
    print(f"{label:3} {name:22} | " + " | ".join(cells) + f" | {by_length(replies, controls, policy, s['cuts']):6.1%}")


def header():
    print(f"{'':3} {'':22} | {'low':^29} | {'high':^29} | {'both':^29}")
    columns = f"{'cuts':>4} {'saved':>6} {'LOSS':>6} {'code':>7}{'ids':>5}"
    print(f"{'':3} {'policy':22} | " + " | ".join([columns] * 3) + " | length")


def read_cuts(replies, policy, seed):
    chosen = [(r, cut(r, policy)) for r in replies]
    chosen = [(r, at) for r, at in chosen if at]
    random.Random(seed).shuffle(chosen)
    for number, (r, at) in enumerate(chosen[:10], 1):
        session = os.path.basename(os.path.dirname(r["path"]))
        for line in open(r["path"], encoding="utf-8", errors="replace"):
            event = json.loads(line)
            if event["type"] == "assistant/message" and (event["data"].get("turn"), event["data"].get("step")) == (r["turn"], r["step"]):
                reasoning, says, code, _, _ = parts(event["data"]["message"])
                break
        print(f"\n===== {number}. {session} turn {r['turn']} step {r['step']} {r['effort']}, {r['ms'] / 1000:.0f} s, "
              f"cut at {at} of {r['length']}; lost {[n for e, n in r['lost'] if e > at]}, "
              f"code {[n for e, n in r['code'] if e > at][:12]}")
        print("--- before the cut\n" + reasoning[max(0, at - 1800):at])
        print("--- after the cut\n" + reasoning[at:at + 1500])
        print("--- the end of the thought\n" + reasoning[-700:])
        print("--- the reply\n" + (says + "\n" + code)[:600])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("-n", type=int, default=150)
    ap.add_argument("--root", default=os.path.expanduser("~/.local/share/dsh-rs/sessions"))
    ap.add_argument("--until", help="only the logs last written before this local time")
    ap.add_argument("--all", action="store_true")
    ap.add_argument("--split", action="store_true")
    ap.add_argument("--read")
    ap.add_argument("--seed", type=int, default=1)
    args = ap.parse_args()
    logs = sorted(glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl")), key=os.path.getmtime)
    if args.until:
        until = datetime.datetime.fromisoformat(args.until).timestamp()
        logs = [p for p in logs if os.path.getmtime(p) <= until]
    logs = logs[-args.n:]
    with multiprocessing.Pool(4) as pool:
        scans = pool.map(scan, logs, chunksize=2)
    totals, replies, controls = collections.Counter(), [], []
    for _, total, found, made in scans:
        totals.update(total)
        replies.extend(found)
        controls.extend(made)
    if args.read:
        read_cuts(replies, next(p for _, name, p in grid() if name == args.read), args.seed)
        return
    ms = sum(v for k, v in totals.items() if isinstance(k, str))
    count = sum(v for k, v in totals.items() if isinstance(k, tuple))
    print(f"{len(logs)} sessions, {count} replies, {ms / 3.6e6:.1f} h of model time; {len(replies)} replies with more "
          f"than {FLOOR} characters of reasoning: "
          f"{sum(r['ms'] for r in replies) / ms:.1%} of the time")
    for effort in ("low", "high", "xhigh"):
        group = [r for r in replies if r["effort"] == effort]
        if group:
            print(f"  {effort}: {totals[effort, 'n']} replies, {len(group)} long, "
                  f"{sum(r['writes'] for r in group)} of them write code")
    print(f"  LOSS if the whole thought were cut: {sum(bool(r['lost']) for r in replies) / len(replies):.1%}; "
          f"{len(controls)} control texts")
    if args.split:
        half = set(logs[:len(logs) // 2])
        for name, old in (("older half", True), ("newer half", False)):
            mine = [x for x in scans if (x[0] in half) == old]
            group = [r for x in mine for r in x[2]]
            made = [c for x in mine for c in x[3]]
            t = sum(v for x in mine for k, v in x[1].items() if isinstance(k, str))
            if old:
                scored = score_all(group, made, t)
                chosen = [(inside(scored, f) or [None])[0] for f in "ABCD"]
            print(f"{name}:")
            for b in filter(None, chosen):
                s = score(group, b[3], t)
                print(f"  {b[1]} {b[2]:22} cuts {s['cuts']:4d}  saved {s['share']:5.1%}  LOSS {s['loss']:5.1%}  "
                      f"length {by_length(group, made, b[3], s['cuts']):5.1%}")
        return
    header()
    scored = score_all(replies, controls, ms)
    rows = [x for x in scored if args.all or x[1] in "AB"]
    most = max(inside(scored, least=0), key=lambda x: x[0]["share"])
    if not args.all:
        rows += [most]
        for f in "CD":
            rows += inside(scored, f)[:8]
    for _, family, name, policy in rows:
        show(family, name, policy, replies, totals, controls)
    print(f"most time saved: {most[1]} {most[2]}")
    good = inside(scored)
    print(f"winner: {good[0][1]} {good[0][2]}" if good else
          f"no policy saves {LEAST_SAVED:.0%} with a LOSS of {LIMIT_LOSS:.0%} or less")


if __name__ == "__main__":
    main()
