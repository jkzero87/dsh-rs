#!/usr/bin/env python3
"""Compares what to forget at a prune, over real session logs. No model runs.

Every policy carries its own copy of the context through the whole session: the
logged messages are appended in order, and when the estimate passes the trigger
the policy decides what stays. The logs are only read.

Policies (the target is a share of the trigger):
  P0    today: every old result over 600 characters is cut, all at once
  P1    whole results: duplicates, then other results and files, then files
        edited or named in the user's messages; oldest first; stop at target
  P2    per function: duplicates, then what was never used, oldest first, then
        the used functions, least recently used first; stop at target
  P3    P2 in the order of P1: the working files go last
  best  keeps what the next 20 steps read again (it looks ahead)
  log   what the session really did (its logged prunes and summaries)

A function counts as used when, after the read, the model wrote its name, edited
it, or read it again after this policy had forgotten it.

Price: tokens = bytes of the policy's context * ratio, and the ratio is the last
logged usage (input + cache) over the bytes of the request it answered, rebuilt
from the log. The compactor prices the same way. A cut result costs its cut text;
a card costs its signature lines plus one line of heading.

When a policy cannot get under 90% of the trigger it pays a summary, like the
engine: everything between the opening and the tail becomes one message.

Score: the anchors are the logged prune batches, the same for every policy. Of
the characters `read` returned in the 20 steps after an anchor, on lines last
read before it, the share that stands whole in the policy's context at the
moment of the second read. `all` counts every anchor. `alone` leaves out the
reads that came after a logged summary: until 2026-12-23 a prune landed together
with the summary that followed, and what a summary took no prune could keep.
`summary` is the share of the same characters that the policy's own summaries
took. `once` is the kindest view: at every anchor the policy takes over the real
context, decides one time and is not asked again before the next anchor.

Limits: the later reads are the ones the session made after the real prune, and
a read that a better policy would have saved is still appended. A replay cannot
show that the model reads less (arXiv 2603.09023: 0.03% faults offline, 97% live).

Usage: python3 tools/forget.py [-n 150] [--root DIR] [--until T] [--worst 5]
"""
import argparse
import bisect
import collections
import datetime
import functools
import glob
import json
import multiprocessing
import os
import re
import statistics

TRIGGER = 107_520
TAIL = 0.17
WINDOW = 20
KEEP_THOUGHT = 400  # characters a shortened thought keeps
THOUGHT_MARK = 100
HEAD_BYTES = 14_000  # developer message and tools
SUMMARY_BYTES = 11_000 + 7_000  # median logged summary, plus the notebook
CARD_HEAD = 160
OPENING = {"user", "agent-instructions", "runtime-context", "time-context"}
LINE = re.compile(r"^(\d+): ?(.*)$", re.S)
WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]{3,}")
RUST = re.compile(
    r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:(?:const|async|unsafe|extern(?:\s+\"C\")?)\s+)*"
    r"(fn|struct|enum|trait|union|macro_rules!)\s+(\w+)"
)
RUST_ONE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(const|static|type)\s+(?:mut\s+)?(\w+)\s*[:=<]")
RUST_BOX = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(impl\b|mod\s+\w+\s*\{|trait\s)")
PYTHON = re.compile(r"^(\s*)(?:async\s+)?(def|class)\s+(\w+)")
POLICIES = [("P0", 0)] + [(p, t) for p in ("P1", "P2", "P3") for t in (55, 65, 75)] + [("best", 0), ("log", 0)]


def size(text):
    return len(json.dumps(text, ensure_ascii=False).encode("utf-8", "replace"))


class Unit:
    """A run of lines of one read: a function, or what lies between two."""

    __slots__ = ("first", "last", "name", "bytes", "sig", "uses")

    def __init__(self, first, last, name, sig):
        self.first, self.last, self.name, self.sig = first, last, name, sig
        self.bytes, self.uses = 0, []


def rust_units(lines):
    out, i, n = [], 0, len(lines)
    while i < n:
        text = lines[i][1]
        if RUST_BOX.match(text) and "{" in text:
            out.append(Unit(i, i, None, size(text)))
            i += 1
            continue
        one = RUST_ONE.match(text)
        match = RUST.match(text)
        if one and not match:
            j = i
            while j < n - 1 and not lines[j][1].rstrip().endswith(";"):
                j += 1
            whole = sum(size(lines[k][1]) + 6 for k in range(i, j + 1))
            out.append(Unit(i, j, one[2], whole if whole < 300 else size(text) + 6))
            i = j + 1
            continue
        if not match:
            i += 1
            continue
        indent, word, name = match[1], match[2], match[3]
        j = i
        while j < n - 1 and "{" not in lines[j][1] and not lines[j][1].rstrip().endswith(";"):
            j += 1
        sig_end, end = j, j
        opened = lines[j][1].rstrip()
        if "{" in opened and not opened.endswith("}") and not opened.endswith(";"):
            while end < n - 1 and not re.match(re.escape(indent) + r"\}", lines[end][1]):
                end += 1
        whole = word in ("struct", "enum")
        sig = sum(size(lines[k][1]) + 6 for k in range(i, (end if whole else sig_end) + 1))
        out.append(Unit(i, end, name, sig))
        i = end + 1
    return out


def python_units(lines):
    out, starts = [], []
    for i, (_, text) in enumerate(lines):
        match = PYTHON.match(text)
        if match:
            starts.append((i, len(match[1]), match[2], match[3]))
    for k, (i, indent, word, name) in enumerate(starts):
        stop = starts[k + 1][0] if k + 1 < len(starts) else len(lines)
        end = i
        for j in range(i + 1, stop):
            text = lines[j][1]
            if text.strip():
                if len(text) - len(text.lstrip()) <= indent and not text.lstrip().startswith(")"):
                    break
                end = j
        out.append(Unit(i, end, name, size(lines[i][1]) + 6))
    return out


def markdown_units(lines):
    starts, fenced = [], False
    for i, (_, text) in enumerate(lines):
        if text.lstrip().startswith("```"):
            fenced = not fenced
        elif not fenced and re.match(r"#{1,6} ", text):
            starts.append(i)
    ends = [s - 1 for s in starts[1:]] + [len(lines) - 1]
    return [Unit(s, e, None, size(lines[s][1]) + 6) for s, e in zip(starts, ends)]


SPLIT = {".rs": rust_units, ".py": python_units, ".md": markdown_units}


class Item:
    """One message of the conversation."""

    __slots__ = ("at", "step", "kind", "bytes", "path", "lines", "units", "same", "cut", "numbers", "chars", "thinking", "short")

    def __init__(self, at, step, kind, nbytes):
        self.at, self.step, self.kind, self.bytes = at, step, kind, nbytes
        self.path = self.lines = self.units = self.same = None
        self.cut, self.numbers, self.chars, self.thinking = nbytes, frozenset(), 0, 0
        self.short = None  # the thinking once shortened, None when it stays

    def content(self, text, same):
        self.same, self.chars = same, len(text)
        if len(text) > 8192:
            self.cut = size(text[:4096]) + size(text[-1024:]) + 60
        elif len(text) > 600:
            self.cut = size(text[:300]) + 110

    def read(self, path, lines):
        self.path, self.lines = path, lines
        self.numbers = frozenset(number for number, _ in lines)
        split = SPLIT.get(os.path.splitext(path)[1])
        if not split or self.chars <= 600:
            return
        named, units, at = split(lines), [], 0
        for unit in named:
            if unit.first > at:
                units.append(Unit(at, unit.first - 1, None, 0))
            units.append(unit)
            at = unit.last + 1
        if at < len(lines):
            units.append(Unit(at, len(lines) - 1, None, 0))
        for unit in units:
            unit.bytes = sum(size(lines[k][1]) + 6 for k in range(unit.first, unit.last + 1))
            unit.sig = min(unit.sig, unit.bytes)
        self.units = units


def result_text(event):
    content = event["data"]["message"].get("content")
    if isinstance(content, str):
        return content
    return "\n".join(b.get("text", "") for b in content or [] if b.get("type") == "text")


def read_lines(text):
    if not text.startswith("<path>") or "</path>" not in text:
        return None, []
    start = text.find("<content>\n")
    if start < 0:
        return None, []
    lines = []
    for raw in text[start + len("<content>\n") :].split("\n"):
        match = LINE.match(raw)
        if not match or (lines and int(match[1]) != lines[-1][0] + 1):
            break
        lines.append((int(match[1]), match[2]))
    return text[len("<path>") : text.index("</path>")], lines


class Policy:
    """One context. `kept[at]` is None for a whole item, else the kept units."""

    def __init__(self, name, target, world):
        self.name, self.target, self.world = name, target / 100 * TRIGGER, world
        self.live = []  # the items still in the conversation, in order
        self.now = {}  # item -> bytes now
        self.kept = {}  # item -> set of units that stand whole (absent: all)
        self.total = HEAD_BYTES
        self.pinned = {}  # (path, line number) -> forgotten here, then read again
        self.gone = set()  # (path, line number) forgotten here
        self.batches, self.freed, self.summaries, self.steps, self.guard = 0, [], 0, [], 0
        self.fills = []
        self.deeper, self.deep = False, 0
        self.bare = set()  # assistant messages without their thinking
        self.by_summary = set()  # of `gone`, the lines a summary took

    def fork(self, name, target):
        """A policy that takes over this context and decides once."""
        other = Policy(name, target, self.world)
        other.live, other.now, other.kept = list(self.live), dict(self.now), dict(self.kept)
        other.bare = set(self.bare)
        other.total, other.pinned, other.gone = self.total, dict(self.pinned), set(self.gone)
        return other

    def push(self, item):
        self.live.append(item)
        self.now[item.at] = item.bytes
        self.total += item.bytes
        if item.path:
            for number in item.numbers:
                key = (item.path, number)
                if key in self.gone:
                    self.gone.discard(key)
                    self.pinned[key] = item.at

    def set(self, item, nbytes, kept):
        nbytes = min(nbytes, self.now[item.at])
        self.total += nbytes - self.now[item.at]
        self.now[item.at] = nbytes
        if item.path:
            before = self.standing(item)
            self.kept[item.at] = kept
            lost = before - self.standing(item)
            for number in lost:
                self.gone.add((item.path, number))
                self.by_summary.discard((item.path, number))
        else:
            self.kept[item.at] = kept

    def standing(self, item):
        kept = self.kept.get(item.at)
        if kept is None:
            return item.numbers
        out = set()
        for index in kept:
            unit = item.units[index]
            out.update(item.lines[k][0] for k in range(unit.first, unit.last + 1))
        return out

    def old(self, ratio):
        budget, size_, cut = TAIL * TRIGGER, 0, len(self.live)
        while cut > self.world.opening:
            cut -= 1
            size_ += self.now[self.live[cut].at] * ratio
            if size_ >= budget:
                break
        while cut > self.world.opening and self.live[cut].kind == "tool":
            cut -= 1
        return self.live[self.world.opening : cut], cut

    def step(self, ratio, step, estimate=0):
        if self.name == "log" or max(estimate, self.total * ratio) <= TRIGGER - 1:
            return
        before = self.total
        old, cut = self.old(ratio)
        results = [i for i in old if i.kind == "tool" and i.chars > 600]
        self.deeper = self.world.guard and self.growth() * ratio > TRIGGER - self.target
        self.deep += self.deeper
        state = dict(self.now), dict(self.kept), set(self.gone), set(self.by_summary), set(self.bare)
        self.fill(old, cut, ratio)
        if self.world.short_thought:
            for item in old:
                if item.short is None or item.at in self.bare or item.step > step - 10:
                    continue
                if self.done(ratio):
                    break
                self.bare.add(item.at)
                self.total -= item.thinking - item.short
                self.now[item.at] -= item.thinking - item.short
        if self.world.drop_thinking:
            for item in old:
                if item.thinking and item.at not in self.bare and not self.done(ratio):
                    self.bare.add(item.at)
                    self.total -= item.thinking
                    self.now[item.at] -= item.thinking
        getattr(self, "forget_" + self.name.lower())(results, ratio)
        if self.total * ratio > 0.9 * TRIGGER:
            # The engine asks for the summary instead and lands no prune.
            self.now, self.kept, self.gone, self.by_summary, self.bare = state
            self.total = before
            self.summary(cut)
        elif self.total < before:
            if self.steps and step - self.steps[-1] <= 10:
                self.guard += 1
            self.steps.append(step)
            self.batches += 1
            self.freed.append((before - self.total) * ratio)

    def fill(self, old, cut, ratio):
        """What the context holds when the trigger is reached, in tokens."""
        parts = collections.Counter()
        for item in old:
            now = self.now[item.at]
            if item.kind == "assistant":
                thinking = (item.short or 0) if item.at in self.bare else item.thinking
                parts["thinking"] += thinking
                parts["actions"] += now - thinking
            else:
                parts["results" if item.kind == "tool" else "summary"] += now
        parts["tail"] = sum(self.now[i.at] for i in self.live[cut:])
        parts["opening"] = self.total - sum(parts.values())
        self.fills.append({k: v * ratio for k, v in parts.items()})

    def summary(self, cut):
        opening = self.world.opening
        if cut <= opening:
            return
        for item in self.live[opening:cut]:
            self.total -= self.now[item.at]
            if item.path:
                for number in self.standing(item):
                    self.gone.add((item.path, number))
                    self.by_summary.add((item.path, number))
        note = Item(-1 - self.summaries, 0, "user", SUMMARY_BYTES)
        self.live[opening:cut] = [note]
        self.now[note.at] = SUMMARY_BYTES
        self.total += SUMMARY_BYTES
        self.summaries += 1

    def done(self, ratio):
        return self.total * ratio <= (0.65 * TRIGGER if self.deeper else self.target)

    def growth(self):
        """The bytes of the last 10 steps: what the next 10 are expected to add."""
        steps, total = 0, 0
        for item in reversed(self.live[self.world.opening :]):
            total += self.now[item.at]
            steps += item.kind == "assistant"
            if steps == 10:
                break
        return total

    def mask(self, item):
        if item.at not in self.kept:
            self.set(item, item.cut, frozenset())

    def forget_p0(self, results, ratio):
        for item in results:
            self.mask(item)

    def forget_best(self, results, ratio):
        for item in results:
            if item.path and any(self.world.soon(item.path, n) for n in item.numbers):
                continue
            self.mask(item)

    def duplicates(self, results):
        """The newer copies: line keys and calls, from the newest item back."""
        newer = {}
        calls = {}
        for item in self.live:
            if item.path:
                for number in self.standing(item):
                    newer[(item.path, number)] = item.at
            elif item.same:
                calls[item.same] = item.at
        return newer, calls

    def forget_p1(self, results, ratio):
        newer, calls = self.duplicates(results)
        for item in results:
            if self.done(ratio):
                return
            if item.path and item.numbers:
                if all(newer.get((item.path, n), -1) > item.at for n in item.numbers):
                    self.mask(item)
            elif calls.get(item.same, -1) > item.at:
                self.mask(item)
        for item in sorted(results, key=lambda i: (self.world.working(i.path), i.at)):
            if self.done(ratio):
                return
            self.mask(item)

    def card(self, item, kept):
        cost = CARD_HEAD + sum(u.bytes if k in kept else u.sig for k, u in enumerate(item.units))
        self.set(item, cost, frozenset(kept))

    def pinned_in(self, item, first, last):
        return any(self.pinned.get((item.path, item.lines[k][0]), item.at + 1) <= item.at for k in range(first, last + 1))

    def last_use(self, item, unit):
        """The last use of a function after the read, or None."""
        now, last = self.world.now, None
        if unit.name:
            when = self.world.mentions.get(unit.name, ())
            index = bisect.bisect_right(when, now) - 1
            if index >= 0 and when[index] > item.at:
                last = when[index]
        for at in unit.uses:
            if item.at < at <= now:
                last = max(last or 0, at)
        for k in range(unit.first, unit.last + 1):
            pin = self.pinned.get((item.path, item.lines[k][0]))
            if pin is not None and pin <= item.at:
                last = max(last or 0, item.at)
                break
        return last

    def forget_p2(self, results, ratio, order=None):
        order = order or (lambda item: 0)
        newer, calls = self.duplicates(results)
        for item in results:
            if self.done(ratio):
                return
            if item.units:
                kept = self.kept.get(item.at)
                kept = set(range(len(item.units))) if kept is None else set(kept)
                stale = {
                    k
                    for k in kept
                    if all(
                        newer.get((item.path, item.lines[j][0]), -1) > item.at
                        for j in range(item.units[k].first, item.units[k].last + 1)
                    )
                }
                if stale:
                    self.card(item, kept - stale)
            elif item.path and item.numbers:
                if all(newer.get((item.path, n), -1) > item.at for n in item.numbers):
                    self.mask(item)
            elif calls.get(item.same, -1) > item.at:
                self.mask(item)
        for rank in sorted({order(i) for i in results}):
            part = [i for i in results if order(i) == rank]
            used = []
            for item in part:
                if self.done(ratio):
                    return
                if not item.units:
                    if item.path and item.lines and item.at not in self.kept and self.pinned_in(item, 0, len(item.lines) - 1):
                        used.append((True, item.at, item.at, None, item))
                    else:
                        self.mask(item)
                    continue
                kept = self.kept.get(item.at)
                kept = set(range(len(item.units))) if kept is None else set(kept)
                keep = set()
                for k in kept:
                    last = self.last_use(item, item.units[k])
                    if last is not None:
                        keep.add(k)
                        unit = item.units[k]
                        used.append((self.pinned_in(item, unit.first, unit.last), last, item.at, k, item))
                if keep != kept:
                    self.card(item, keep)
            for _, _, _, k, item in sorted(used, key=lambda u: u[:3]):
                if self.done(ratio):
                    return
                if k is None:
                    self.mask(item)
                    continue
                kept = self.kept.get(item.at)
                kept = set(range(len(item.units))) if kept is None else set(kept)
                self.card(item, kept - {k})

    def forget_p3(self, results, ratio):
        self.forget_p2(results, ratio, lambda item: self.world.working(item.path))


class World:
    def __init__(self):
        self.opening, self.now, self.clock, self.drop_thinking = 0, 0, 0, False
        self.short_thought, self.guard = 0, False
        self.mentions = collections.defaultdict(list)
        self.edited, self.asked = set(), ""
        self.reads = collections.defaultdict(list)  # (path, number) -> steps

    def working(self, path):
        return bool(path) and (path in self.edited or os.path.basename(path) in self.asked)

    def soon(self, path, number):
        when = self.reads.get((path, number), ())
        index = bisect.bisect_right(when, self.clock)
        return index < len(when) and when[index] <= self.clock + WINDOW


def load(log):
    events = []
    with open(log, encoding="utf-8", errors="replace") as lines:
        for raw in lines:
            try:
                events.append(json.loads(raw))
            except ValueError:
                pass
    return events


def scan(log, drop_thinking=False, short_thought=0, guard=False):
    events = load(log)
    if not any(e.get("type") == "compaction/prune" for e in events):
        return None
    world, cwd, calls, step = World(), "/", {}, 0
    world.drop_thinking, world.short_thought, world.guard = drop_thinking, short_thought, guard
    # First pass: when every line is read, for `best`.
    for event in events:
        if event.get("type") == "step/start":
            step += 1
        elif event.get("type") == "tool/result" and not event["data"]["message"].get("isError"):
            path, lines = read_lines(result_text(event))
            for number, _ in lines:
                world.reads[(path, number)].append(step)
    policies = [Policy(name, target, world) for name, target in POLICIES]
    real = policies[-1]
    score = {p: [0, 0, 0, 0, 0] for p in policies}  # alone, alone and not edited, all, alone but a summary took it, once
    asked = [0, 0, 0]
    once = []  # the policies that decided from the real context at the anchor
    alone = False  # no logged summary since the anchor
    ratio, step, anchor, anchor_at, opening = None, 0, None, 0, True
    last_read, edited, reads_of = {}, {}, collections.defaultdict(list)
    at, last_prune_step = 0, None

    def push(kind, nbytes):
        nonlocal at
        at += 1
        world.now = at
        item = Item(at, step, kind, nbytes)
        return item

    for event in events:
        kind, data = event.get("type"), event.get("data", {})
        if kind == "session":
            cwd = event.get("cwd") or "/"
        elif kind == "step/start":
            step += 1
            world.clock = step
        elif kind == "user/message":
            text = result_text({"data": {"message": data}})
            source = data.get("source", {}).get("kind") or "user"
            if source == "notebook":
                # Only the real run was given it; a policy's summary has its own.
                item = push("user", size(text) + 30)
                real.push(item)
                continue
            if source == "user":
                world.asked += "\n" + text
            if opening and source in OPENING:
                world.opening += 1
            item = push("user", size(text) + 30)
            for policy in policies:
                policy.push(item)
        elif kind == "assistant/message":
            opening = False
            message = data["message"]
            usage = data.get("usage") or message.get("usage") or {}
            prompt = (usage.get("inputTokens") or 0) + (usage.get("cacheReadTokens") or 0)
            # The request goes out now: every policy checks its trigger first.
            if ratio:
                for policy in policies:
                    policy.step(ratio, step)
            if prompt > 0:
                ratio = prompt / real.total
            texts = []
            for block in message.get("content") or []:
                texts.append(block.get("text") or block.get("arguments") or "")
            nbytes = sum(size(t) + 40 for t in texts) + 40
            item = push("assistant", nbytes)
            item.thinking = sum(size(b.get("text") or "") for b in message.get("content") or [] if b.get("type") == "reasoning")
            thought = "".join(b.get("text") or "" for b in message.get("content") or [] if b.get("type") == "reasoning")
            if short_thought and len(thought) > short_thought:
                item.short = min(item.thinking, size(thought[-KEEP_THOUGHT:]) + THOUGHT_MARK)
            for word in {w for t in texts for w in WORD.findall(t)}:
                world.mentions[word].append(at)
            for policy in policies:
                policy.push(item)
        elif kind == "tool/call":
            calls[data["callId"]] = (data["name"], data["arguments"])
        elif kind == "tool/result":
            message = data["message"]
            text = result_text(event)
            name, arguments = calls.pop(message.get("toolCallId"), (None, ""))
            error = message.get("isError")
            item = push("tool", size(text) + 80)
            item.content(text, (name, arguments))
            if name in ("edit", "write") and not error:
                try:
                    args = json.loads(arguments)
                    path = os.path.realpath(os.path.join(cwd, os.path.expanduser(args["file_path"])))
                except (ValueError, KeyError, TypeError):
                    path, args = None, {}
                if path:
                    world.edited.add(path)
                    edited[path] = at
                    old = [l.strip() for l in str(args.get("old_string") or "").split("\n") if l.strip()]
                    for read in reads_of[path] if old else ():
                        texts = [t.strip() for _, t in read.lines]
                        for i, t in enumerate(texts):
                            if t == old[0] or (len(old) == 1 and old[0] in t):
                                for unit in read.units or ():
                                    if unit.first <= i <= unit.last:
                                        unit.uses.append(at)
            path, lines = (None, [])
            if name == "read" and not error:
                path, lines = read_lines(text)
            if path and lines:
                item.read(path, lines)
                reads_of[path].append(item)
                again = []
                if anchor is not None and step - anchor <= WINDOW:
                    for number, line in lines:
                        old = last_read.get((path, number))
                        if old is not None and old <= anchor_at:
                            again.append((number, len(line) + len(str(number)) + 3, edited.get(path, -1) < old))
                parts = lambda chars, clean: (chars * alone, chars * (alone and clean), chars)
                for number, chars, clean in again:
                    asked = [a + b for a, b in zip(asked, parts(chars, clean))]
                if again:
                    for policy in policies:
                        there = set()
                        for other in policy.live:
                            if other.path == path:
                                there |= policy.standing(other)
                        for number, chars, clean in again:
                            if number in there:
                                for k, more in enumerate(parts(chars, clean)):
                                    score[policy][k] += more
                            elif alone and (path, number) in policy.by_summary:
                                score[policy][3] += chars
                    for policy, other in zip(policies, once if alone else ()):
                        there = set()
                        for read in other.live:
                            if read.path == path:
                                there |= other.standing(read)
                        score[policy][4] += sum(chars for number, chars, _ in again if number in there)
                for number, _ in lines:
                    last_read[(path, number)] = at
            for policy in policies + once:
                policy.push(item)
        elif kind == "compaction/prune":
            index = data["shadowedRange"]["start"]
            if last_prune_step != step and ratio:
                once = [real.fork(name, target) for name, target in POLICIES]
                for policy in once:
                    policy.step(ratio, step, TRIGGER)
            if index < len(real.live) and real.live[index].kind == "tool":
                before = real.total
                real.mask(real.live[index])
                if last_prune_step != step:
                    real.batches += 1
                    real.freed.append(0)
                    anchor, anchor_at, last_prune_step, alone = step, at, step, True
                real.freed[-1] += (before - real.total) * (ratio or 0)
        elif kind == "compaction/summary":
            alone = False
            start, end = data["shadowedRange"]["start"], data["shadowedRange"]["end"]
            nbytes = size(result_text({"data": {"message": {"content": data["summary"]}}}))
            nbytes += len(data.get("userMessagesBlock") or "") + 500
            for old in real.live[start : end + 1]:
                real.total -= real.now[old.at]
            note = Item(-1 - real.summaries, 0, "user", nbytes)
            real.live[start : end + 1] = [note]
            real.now[note.at] = nbytes
            real.total += nbytes
            real.summaries += 1
    name = os.path.basename(os.path.dirname(log)).replace("session-", "")[:8]
    rows = [(score[p], p.batches, p.freed, p.summaries, p.guard, p.fills) for p in policies]
    return name, asked, rows


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("-n", type=int, default=150, help="how many sessions, newest first")
    parser.add_argument("--root", default=os.path.expanduser("~/.local/share/dsh-rs/sessions"))
    parser.add_argument("--until", help="leave out logs last written after this local time")
    parser.add_argument("--worst", type=int, default=5)
    parser.add_argument("-j", "--jobs", type=int, default=4)
    parser.add_argument("--drop-thinking", action="store_true",
                        help="what if every policy let go of the old thinking first, up to its target")
    parser.add_argument("--short-thought", type=int, default=0, metavar="CHARS",
                        help="old thoughts over this size keep their last 400 characters, oldest first, up to "
                        "the target; the tail and the last 10 steps keep theirs whole")
    parser.add_argument("--guard", action="store_true",
                        help="go down to 65%% when the last 10 steps grew more than the target leaves free")
    args = parser.parse_args()
    logs = glob.glob(os.path.join(args.root, "*", "*", "session.v4.jsonl"))
    if args.until:
        limit = datetime.datetime.fromisoformat(args.until).timestamp()
        logs = [log for log in logs if os.path.getmtime(log) <= limit]
    logs = sorted(logs, key=os.path.getmtime, reverse=True)[: args.n]
    # The large logs first, so no worker is left alone with one at the end.
    logs.sort(key=os.path.getsize, reverse=True)
    with multiprocessing.Pool(args.jobs) as pool:
        work = functools.partial(scan, drop_thinking=args.drop_thinking, short_thought=args.short_thought, guard=args.guard)
        sessions = [s for s in pool.map(work, logs, chunksize=1) if s]
    total = [sum(s[1][k] for s in sessions) for k in range(3)]
    print(f"{len(sessions)} sessions with a prune; read again in the {WINDOW} steps after one: "
          f"{total[2]} chars; {total[0]} of them with no summary since the prune, "
          f"{total[1]} of these in files not edited in between")
    print(f"{'policy':<9}{'once':>8}{'alone':>8}{'summary':>9}{'not-edited':>12}{'all':>8}{'batches':>9}{'freed':>9}{'<=10 steps':>12}{'summaries':>11}  worst sessions")
    for k, (name, target) in enumerate(POLICIES):
        rows = [s[2][k] for s in sessions]
        freed = [f for r in rows for f in r[2]]
        part = sorted((s[2][k][0][0] / s[1][0], s[0]) for s in sessions if s[1][0] >= 5000)
        worst = " ".join(f"{who}:{100 * share:.0f}%" for share, who in part[: args.worst])
        print(
            f"{name + (f'-{target}' if target else ''):<9}"
            f"{100 * sum(r[0][4] for r in rows) / max(1, total[0]):>7.1f}%"
            f"{100 * sum(r[0][0] for r in rows) / max(1, total[0]):>7.1f}%"
            f"{100 * sum(r[0][3] for r in rows) / max(1, total[0]):>8.1f}%"
            f"{100 * sum(r[0][1] for r in rows) / max(1, total[1]):>11.1f}%"
            f"{100 * sum(r[0][2] for r in rows) / max(1, total[2]):>7.1f}%"
            f"{sum(r[1] for r in rows) / len(rows):>9.1f}"
            f"{statistics.median(freed) if freed else 0:>9.0f}"
            f"{sum(r[4] for r in rows):>12}"
            f"{sum(r[3] for r in rows):>11}  {worst}"
        )
    print("\nwhat fills the context when the trigger is reached, share of the tokens (mean):")
    for k, (name, target) in enumerate(POLICIES[:-1]):
        if name in ("P0", "best") or target == 75:
            fills = [f for s in sessions for f in s[2][k][5]]
            whole = sum(sum(f.values()) for f in fills)
            keys = ("opening", "summary", "thinking", "actions", "results", "tail")
            print(f"{name + (f'-{target}' if target else ''):<9}" + "  ".join(
                f"{key} {100 * sum(f.get(key, 0) for f in fills) / whole:.0f}%" for key in keys))


if __name__ == "__main__":
    main()
