#!/usr/bin/env python3
"""What a short note costs at the size of a prune.

Usage: python3 tools/note_cost.py REQ.json [REQ.json ...]

For each request file, four requests in this order, one at a time:
  warm   the body as it is, with max_completion_tokens 1 (loads the cache)
  skip   the body plus one more user message (the NOTE text),
         max_completion_tokens 4000, "skip_thought": true
  think  the same as skip, without skip_thought
  off    the same as skip, without skip_thought, "reasoning_effort": "off"

"reasoning_effort" is "low" in warm, skip and think. "stream" and
"stream_options" stay as they are in the body; the SSE is read to the end.
Every request has a timeout of 180 seconds.

Prints one table row per request, then the median seconds of skip, think
and off, then the full text of every skip note. If a skip reply has any
reasoning, it stops at once and prints "old server: restart the model".

The API key is read from ~/.config/llama/api_key and never printed.
"""

import json
import statistics
import sys
import time
import urllib.request
from pathlib import Path

URL = "http://127.0.0.1:8094/v1/chat/completions"
KEY_FILE = "~/.config/llama/api_key"
TIMEOUT = 180

NOTE = (
    "Older file reads and command outputs are about to leave this conversation "
    "to free space. Before they go, write what you understood, so you do not "
    "have to read it all again. Do not call a tool. Answer only with a block "
    "between <findings> and </findings>, at most 12 lines, one note per line:\n"
    "- `path` `symbol`: the fact, and why it matters.\n"
    "- Decided: the decision, and its reason.\n"
    "- Ruled out: what does not work, and the evidence.\n"
    "- OPEN: a question that is not settled yet."
)

KINDS = ("warm", "skip", "think", "off")


def read_key():
    return Path(KEY_FILE).expanduser().read_text().strip()


def build_body(base, kind):
    """One variant of the request body; stream and stream_options untouched."""
    body = dict(base)
    if kind == "warm":
        body["max_completion_tokens"] = 1
        body["reasoning_effort"] = "low"
        return body
    body["messages"] = list(base["messages"]) + [{"role": "user", "content": NOTE}]
    body["max_completion_tokens"] = 4000
    if kind == "skip":
        body["skip_thought"] = True
        body["reasoning_effort"] = "low"
    elif kind == "think":
        body["reasoning_effort"] = "low"
    else:  # off
        body["reasoning_effort"] = "off"
    return body


def send(key, body):
    """One streamed request. Returns (seconds, reasoning_chars, text,
    used_tool, usage). Seconds run from sending to the last byte."""
    data = json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        URL,
        data=data,
        headers={
            "Content-Type": "application/json",
            "Authorization": "Bearer " + key,
        },
    )
    t0 = time.monotonic()
    reasoning_chars = 0
    text_parts = []
    used_tool = False
    usage = None
    deadline = t0 + TIMEOUT
    with urllib.request.urlopen(req, timeout=TIMEOUT) as resp:
        for raw in resp:
            if time.monotonic() > deadline:
                raise TimeoutError("no last byte within 180 s")
            line = raw.decode("utf-8", "replace").strip()
            if not line.startswith("data:"):
                continue
            payload = line[len("data:"):].strip()
            if payload == "[DONE]":
                break
            try:
                obj = json.loads(payload)
            except json.JSONDecodeError:
                continue
            if obj.get("usage"):
                usage = obj["usage"]
            for choice in obj.get("choices") or []:
                delta = choice.get("delta") or {}
                rc = delta.get("reasoning_content")
                if isinstance(rc, str):
                    reasoning_chars += len(rc)
                content = delta.get("content")
                if isinstance(content, str):
                    text_parts.append(content)
                if delta.get("tool_calls"):
                    used_tool = True
                if choice.get("finish_reason") == "tool_calls":
                    used_tool = True
    seconds = time.monotonic() - t0
    return seconds, reasoning_chars, "".join(text_parts), used_tool, usage


def findings_lines(text):
    """The non-empty lines between <findings> and </findings>, or None when
    the text does not hold the whole block."""
    i = text.find("<findings>")
    j = text.find("</findings>")
    if i < 0 or j < 0 or j < i:
        return None
    inner = text[i + len("<findings>"):j]
    return [s for s in (line.strip() for line in inner.splitlines()) if s]


def main(argv):
    if len(argv) < 2:
        print("usage: note_cost.py REQ.json [REQ.json ...]", file=sys.stderr)
        return 2
    key = read_key()
    seconds_by_kind = {kind: [] for kind in KINDS}
    skip_notes = []
    for path in argv[1:]:
        try:
            with open(path, encoding="utf-8") as f:
                base = json.load(f)
        except (OSError, json.JSONDecodeError) as exc:
            print(f"{path}: cannot read request file: {exc}", flush=True)
            continue
        for kind in KINDS:
            body = build_body(base, kind)
            try:
                seconds, rc, text, used_tool, usage = send(key, body)
            except Exception as exc:  # keep the run alive, show the failure
                print(f"{path} {kind} ERROR: {type(exc).__name__}: {exc}", flush=True)
                continue
            seconds_by_kind[kind].append(seconds)
            if kind == "skip":
                skip_notes.append((path, text))
            prompt = (usage or {}).get("prompt_tokens", "-")
            cached = ((usage or {}).get("prompt_tokens_details") or {}).get(
                "cached_tokens", "-"
            )
            completion = (usage or {}).get("completion_tokens", "-")
            lines = findings_lines(text)
            block = "no" if lines is None else "yes"
            nlines = "-" if lines is None else len(lines)
            print(
                f"{path} {kind:<5} {seconds:7.2f}s "
                f"prompt={prompt} cached={cached} completion={completion} "
                f"reasoning_chars={rc} text_chars={len(text)} "
                f"findings={block} lines={nlines} tool={'yes' if used_tool else 'no'}",
                flush=True,
            )
            if kind == "skip" and rc > 0:
                print("old server: restart the model", flush=True)
                return 1
    print()
    for kind in ("skip", "think", "off"):
        vals = seconds_by_kind[kind]
        if vals:
            print(f"median seconds {kind}: {statistics.median(vals):.2f}")
        else:
            print(f"median seconds {kind}: (no successful request)")
    print()
    for path, text in skip_notes:
        print(f"--- skip note: {path} ---")
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))