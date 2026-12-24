#!/usr/bin/env python3
"""How much of what `read` returns had been read before (the notebook's yardstick).

Reads the session logs of dsh-rs, never writes. For the last N sessions (by
the log's mtime), it first prints the number that decides (RESULTS.md,
"Notebook"): the share read again before a compaction, in files not edited in
between, over the sessions with a compaction. Then, grouped by the number of
compactions that landed:

  sessions     sessions in the group
  reads        `read` calls that returned file lines
  chars        characters those calls returned (the whole result)
  before       share of chars on lines the session had already read
  before-comp  share of chars on lines last read before a compaction, i.e.
               a compaction landed between the two reads
  not-edited   the same, only for files with no edit or write in between

A compaction is a `compaction/summary` event: a failed attempt and a prune do
not count. The file figures count the files read, edited or written up to each
compaction, one sample per compaction. The bash figure counts the calls where a
`sed -n`, `cat`, `head` or `tail` starts a command and names a file.

A line is a (file, line number) pair: that is what a reader asks for. An edit
moves the lines below it, so `before-comp` counts a range that was read again
after an edit; `not-edited` leaves those files out. Edits made by bash commands
are not seen.

Sessions with a `notebook` message are listed apart from those without one.

Usage: python3 tools/reread.py [-n 150] [--root DIR] [--until YYYY-MM-DDTHH:MM]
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
SEPARATOR = re.compile(r"\n|;|&&|\|\|")
BASH_READ = re.compile(r"^\s*(?:sed\s+-n|cat|head|tail)\s+(?!.*<<)[^|>]*[\w./~]")


def group_of(compactions):
    return "0" if compactions == 0 else "1-2" if compactions <= 2 else "3+"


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


def scan(log):
    s = dict(compactions=0, notebook=False, reads=0, chars=0, before=0, comp=0, clean=0)
    s.update(files=[], bash=0, bash_reads=0)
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
            elif kind == "compaction/summary":
                s["compactions"] += 1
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
                        if old[0] < s["compactions"]:
                            s["comp"] += size
                            if edited.get(path, -1) < old[1]:
                                s["clean"] += size
                    seen[(path, number)] = (s["compactions"], clock)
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


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("-n", type=int, default=150, help="how many sessions, newest first")
    parser.add_argument("--root", default=os.path.expanduser("~/.local/share/dsh-rs/sessions"))
    parser.add_argument("--until", help="leave out logs last written after this local time")
    args = parser.parse_args()
    logs = glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl"))
    if args.until:
        limit = datetime.datetime.fromisoformat(args.until).timestamp()
        logs = [log for log in logs if os.path.getmtime(log) <= limit]
    logs = sorted(logs, key=os.path.getmtime, reverse=True)[: args.n]
    sessions = [scan(log) for log in logs]
    print("read again before a compaction, files not edited in between, sessions with a compaction:")
    for title, notebook in (("with the notebook", True), ("without it", False)):
        part = [s for s in sessions if s["compactions"] and s["notebook"] == notebook]
        chars = sum(s["chars"] for s in part)
        share = f"{100 * sum(s['clean'] for s in part) / chars:.1f}%" if chars else "-"
        print(f"  {title:<18}{share:>6}  ({len(part)} sessions)")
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
