#!/usr/bin/env python3
"""How much of what `read` returns had been read before (the notebook's yardstick).

Reads the session logs of dsh-rs, never writes. For the last N sessions (by
the log's mtime), it first prints the numbers that decide (RESULTS.md, "Forget
by use"), for the sessions that prune by use and for the old ones:

  - the share of chars on lines last read before something was forgotten, in
    files not edited in between: summaries and prune batches count, over the
    sessions with either. Beside it the older number, which counts summaries
    only, over the sessions with a summary.
  - the thinking tokens per step before and after the first prune batch of the
    sessions that pruned. The log has no such count: it is the output tokens of
    the reply times the thinking's share of its characters.

A session prunes by use when its log has a `compaction/batch`. A prune batch is
the `compaction/prune` events of one step.

Then, grouped by the number of compactions that landed:

  sessions     sessions in the group
  reads        `read` calls that returned file lines
  chars        characters those calls returned (the whole result)
  before       share of chars on lines the session had already read
  before-comp  share of chars on lines last read before a compaction, i.e.
               a compaction landed between the two reads
  not-edited   the same, only for files with no edit or write in between

A compaction is a `compaction/summary` event: a failed attempt and a prune do
not count here. The file figures count the files read, edited or written up to each
compaction, one sample per compaction. The bash figure counts the calls where a
`sed -n`, `cat`, `head` or `tail` starts a command and names a file.

A line is a (file, line number) pair: that is what a reader asks for. An edit
moves the lines below it, so `before-comp` counts a range that was read again
after an edit; `not-edited` leaves those files out. Edits made by bash commands
are not seen.

Sessions with a `notebook` message are listed apart from those without one.

--why looks into the sessions that prune by use and forgot six times or more:
every character counted as read again after forgotten, in files not edited in
between, joins one group, the FIRST forgetting that landed after its last
read, by what forgot it, a prune batch or a summary, and the steps from that
forgetting to the new read, 1-20 or over 20. A read in the step the forgetting
landed in counts 1 step. The four groups add up to the total the tool reports
for those sessions; after them, the 10 files with the most characters read
again.

Usage: python3 tools/reread.py [-n 150] [--root DIR] [--until YYYY-MM-DDTHH:MM]
       [--since YYYY-MM-DDTHH:MM] [--why]
"""
import argparse
import datetime
import glob
import json
import os
import re
import statistics

LINE = re.compile(r"^(\d+): ")
GROUPS = ["0", "1-2", "3+"]
FORGOT_GROUPS = ["1-2", "3-5", "6+"]
SEPARATOR = re.compile(r"\n|;|&&|\|\|")
BASH_READ = re.compile(r"^\s*(?:sed\s+-n|cat|head|tail)\s+(?!.*<<)[^|>]*[\w./~]")


def group_of(compactions):
    return "0" if compactions == 0 else "1-2" if compactions <= 2 else "3+"


def forgot_group(forgotten):
    """How many times the session forgot: summaries plus prune batches."""
    if forgotten <= 0:
        return None
    if forgotten <= 2:
        return "1-2"
    if forgotten <= 5:
        return "3-5"
    return "6+"


def result_text(event):
    content = event["data"]["message"].get("content")
    if isinstance(content, str):
        return content
    return "\n".join(b.get("text", "") for b in content or [] if b.get("type") == "text")


def read_lines(text):
    """The file and the [(line number, characters)] of one read result."""
    if not text.startswith("<path>") or "</path>" not in text:
        return None, []
    path = text[len("<path>") : text.index("</path>")]
    start = text.find("<content>\n")
    if start < 0:
        return None, []
    lines, expected = [], None
    for raw in text[start + len("<content>\n") :].split("\n"):
        match = LINE.match(raw)
        if not match or (expected is not None and int(match[1]) != expected):
            break
        expected = int(match[1]) + 1
        lines.append((expected - 1, len(raw) + 1))
    return path, lines


def file_of(arguments, cwd):
    try:
        path = json.loads(arguments).get("file_path")
    except (ValueError, AttributeError):
        return None
    if not isinstance(path, str) or not path.strip():
        return None
    return os.path.realpath(os.path.join(cwd, os.path.expanduser(path)))


def bash_reads(arguments):
    """Whether one bash call reads a file with sed -n, cat, head or tail."""
    try:
        command = json.loads(arguments).get("command")
    except (ValueError, AttributeError):
        return False
    return isinstance(command, str) and any(BASH_READ.match(part) for part in SEPARATOR.split(command))


def thinking_tokens(data):
    sizes = {"reasoning": 0, "other": 0}
    for block in data["message"].get("content") or []:
        text = block.get("text") or block.get("arguments") or ""
        sizes["reasoning" if block.get("type") == "reasoning" else "other"] += len(text)
    output = (data.get("usage") or {}).get("outputTokens") or 0
    return output * sizes["reasoning"] / max(1, sum(sizes.values()))


def scan(log):
    s = dict(compactions=0, notebook=False, reads=0, chars=0, before=0, comp=0, clean=0)
    s.update(files=[], bash=0, bash_reads=0)
    # Prune batches, reads after either kind of forgetting, and (steps,
    # thinking tokens) before and after the first batch.
    s.update(batches=0, by_use=False, forgot=0, thinking=[[0, 0.0], [0, 0.0]])
    # --why: the characters read again after forgotten, by the first forgetting
    # after the last read and the steps from that forgetting to the new read.
    s.update(why={}, why_files={})
    forget_events = []  # every forgetting in log order: (what forgot it, step)
    step, batch_step = 0, None
    seen, edited, calls, files = {}, {}, {}, set()
    clock, cwd = 0, "/"
    with open(log, encoding="utf-8", errors="replace") as lines:
        for raw in lines:
            try:
                event = json.loads(raw)
            except ValueError:
                continue  # the half-written last line of a killed writer
            kind, data = event.get("type"), event.get("data", {})
            if kind == "session":
                cwd = event.get("cwd") or "/"
            elif kind == "user/message":
                s["notebook"] |= data.get("source", {}).get("kind") == "notebook"
            elif kind == "step/start":
                step += 1
            elif kind == "compaction/prune":
                if batch_step != step:
                    batch_step = step
                    s["batches"] += 1
                    forget_events.append(("prune batch", step))
            elif kind == "compaction/batch":
                s["by_use"] = True
            elif kind == "assistant/message":
                part = s["thinking"][s["batches"] > 0]
                part[0] += 1
                part[1] += thinking_tokens(data)
            elif kind == "compaction/summary":
                s["compactions"] += 1
                forget_events.append(("summary", step))
                s["files"].append(len(files))
            elif kind == "tool/call":
                calls[data["callId"]] = (data["name"], data["arguments"])
                if data["name"] == "bash":
                    s["bash"] += 1
                    s["bash_reads"] += bash_reads(data["arguments"])
            elif kind == "tool/result":
                clock += 1
                name, arguments = calls.pop(data["message"].get("toolCallId"), (None, ""))
                if data["message"].get("isError"):
                    continue
                if name in ("edit", "write"):
                    path = file_of(arguments, cwd)
                    if path:
                        edited[path] = clock
                        files.add(path)
                if name != "read":
                    continue
                text = result_text(event)
                path, found = read_lines(text)
                if path is None:
                    continue
                files.add(path)
                s["reads"] += 1
                s["chars"] += len(text)
                for number, size in found:
                    old = seen.get((path, number))
                    if old:
                        s["before"] += size
                        if old[2] < s["compactions"] + s["batches"] and edited.get(path, -1) < old[1]:
                            s["forgot"] += size
                            # --why: the first forgetting after the last read is
                            # forget_events[old[2]]; a read in that step counts 1.
                            kind_for, at_step = forget_events[old[2]]
                            steps = step - at_step + 1
                            key = (kind_for, "1-20" if steps <= 20 else "over 20")
                            s["why"][key] = s["why"].get(key, 0) + size
                            s["why_files"][path] = s["why_files"].get(path, 0) + size
                        if old[0] < s["compactions"]:
                            s["comp"] += size
                            if edited.get(path, -1) < old[1]:
                                s["clean"] += size
                    seen[(path, number)] = (s["compactions"], clock, s["compactions"] + s["batches"])
    return s


def percentile(values, share):
    values = sorted(values)
    return values[min(len(values) - 1, int(share * len(values)))] if values else 0


def row(label, sessions):
    total = {k: sum(s[k] for s in sessions) for k in ("reads", "chars", "before", "comp", "clean")}
    share = lambda key: f"{100 * total[key] / total['chars']:.1f}%" if total["chars"] else "-"
    print(
        f"{label:<12}{len(sessions):>9}{total['reads']:>8}{total['chars']:>12}"
        f"{share('before'):>9}{share('comp'):>13}{share('clean'):>12}"
    )


def share_of(sessions, key):
    chars = sum(s["chars"] for s in sessions)
    share = f"{100 * sum(s[key] for s in sessions) / chars:.1f}%" if chars else "-"
    return f"{share:>6} ({len(sessions)} sessions)"


def decide(sessions):
    """The two numbers of the rule, the sessions that prune by use first."""
    kinds = (("prune by use", True), ("before it", False))
    print("read again after it was forgotten, files not edited in between:")
    for title, by_use in kinds:
        part = [s for s in sessions if s["by_use"] == by_use]
        forgot = share_of([s for s in part if s["compactions"] or s["batches"]], "forgot")
        only = share_of([s for s in part if s["compactions"]], "clean")
        print(f"  {title:<14}{forgot}   counting summaries only {only}")
    print("read again after forgotten, by how many times the session forgot (summaries + prune batches):")
    print(f"  {'':<14}" + "".join(f"{g:>15}" for g in FORGOT_GROUPS))
    for title, by_use in kinds:
        part = [s for s in sessions if s["by_use"] == by_use]
        cells = ""
        for group in FORGOT_GROUPS:
            members = [s for s in part if forgot_group(s["compactions"] + s["batches"]) == group]
            chars = sum(s["chars"] for s in members)
            cell = f"{100 * sum(s['forgot'] for s in members) / chars:.1f}% ({len(members)})" if chars else "-"
            cells += f"{cell:>15}"
        print(f"  {title:<14}{cells}")
    print("thinking tokens per step, sessions with a prune, before and after their first one:")
    for title, by_use in kinds:
        part = [s for s in sessions if s["by_use"] == by_use and s["batches"]]
        steps = [sum(s["thinking"][k][0] for s in part) for k in (0, 1)]
        if not all(steps):
            print(f"  {title:<14}     - ({len(part)} sessions)")
            continue
        before, after = (sum(s["thinking"][k][1] for s in part) / steps[k] for k in (0, 1))
        print(f"  {title:<14}{before:>6.0f} -> {after:.0f} ({100 * (after / before - 1):+.0f}%), {len(part)} sessions")


def why(sessions):
    """--why: the 6+ prune-by-use sessions, by the first forgetting after the
    last read, and the files most read again."""
    part = [s for s in sessions if s["by_use"] and forgot_group(s["compactions"] + s["batches"]) == "6+"]
    print("why the 6+ prune-by-use sessions read again what they forgot (files")
    print("not edited in between), by the first forgetting after the last read:")
    if not part:
        print("  no session among these prunes by use and forgot 6+ times")
        return
    total = sum(s["forgot"] for s in part)
    if not total:
        print(f"  the {len(part)} sessions read nothing again after forgetting")
        return
    groups, files = {}, {}
    for s in part:
        for key, chars in s["why"].items():
            groups[key] = groups.get(key, 0) + chars
        for path, chars in s["why_files"].items():
            files[path] = files.get(path, 0) + chars
    share = lambda chars: f"{100 * chars / total:.1f}%"
    print(f"  {'what forgot it':<16}{'steps from it':>20}{'chars':>12}{'share':>9}")
    for kind in ("prune batch", "summary"):
        for steps in ("1-20", "over 20"):
            chars = groups.get((kind, steps), 0)
            print(f"  {kind:<16}{steps:>20}{chars:>12}{share(chars):>9}")
    print(f"  {'total':<16}{'':>20}{total:>12}{share(total):>9}  {len(part)} sessions")
    print("the 10 files with the most characters read again:")
    for path, chars in sorted(files.items(), key=lambda kv: (-kv[1], kv[0]))[:10]:
        print(f"  {path:<52}{chars:>12}{share(chars):>9}")


def first_event_time(log):
    """The time of the log's first event, in seconds since the epoch."""
    with open(log, encoding="utf-8", errors="replace") as lines:
        for raw in lines:
            try:
                event = json.loads(raw)
            except ValueError:
                continue
            moment = event.get("createdAt") or event.get("time")
            return moment / 1000 if moment else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("-n", type=int, default=150, help="how many sessions, newest first")
    parser.add_argument("--root", default=os.path.expanduser("~/.local/share/dsh-rs/sessions"))
    parser.add_argument("--until", help="leave out logs last written after this local time")
    parser.add_argument("--since", help="leave out logs that started before this local time")
    parser.add_argument("--why", action="store_true", help="look into the 6+ prune-by-use sessions: why they read again what they forgot")
    args = parser.parse_args()
    logs = glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl"))
    if args.until:
        limit = datetime.datetime.fromisoformat(args.until).timestamp()
        logs = [log for log in logs if os.path.getmtime(log) <= limit]
    if args.since:
        limit = datetime.datetime.fromisoformat(args.since).timestamp()
        logs = [log for log in logs if first_event_time(log) >= limit]
    logs = sorted(logs, key=os.path.getmtime, reverse=True)[: args.n]
    sessions = [scan(log) for log in logs]
    decide(sessions)
    if args.why:
        why(sessions)
    print()
    header = f"{'compactions':<12}{'sessions':>9}{'reads':>8}{'chars':>12}{'before':>9}{'before-comp':>13}{'not-edited':>12}"
    for title, notebook in (("without a notebook message", False), ("with a notebook message", True)):
        part = [s for s in sessions if s["notebook"] == notebook]
        print(f"{title}: {len(part)} sessions")
        if not part:
            print()
            continue
        print(header)
        for group in GROUPS:
            row(group, [s for s in part if group_of(s["compactions"]) == group])
        row("1+", [s for s in part if s["compactions"]])
        row("all", part)
        files = [count for s in part for count in s["files"]]
        if files:
            print(
                f"files used up to a compaction ({len(files)}): median {statistics.median(files):g}, "
                f"p90 {percentile(files, 0.9)}, maximum {max(files)}"
            )
            calls = sum(s["bash"] for s in part if s["compactions"])
            reading = sum(s["bash_reads"] for s in part if s["compactions"])
            print(f"bash calls in the 1+ sessions: {calls}, of them reading files: {reading}")
        print()


if __name__ == "__main__":
    main()
