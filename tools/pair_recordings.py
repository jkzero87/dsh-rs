#!/usr/bin/env python3
"""Pair recorded HTTP chat requests with the SLOT-protocol PROMPT/BGEN they caused.

Usage: pair_recordings.py <oracle-dir>        e.g. scratch/e4/oracle-1

Reads (never writes) the recordings:
  <oracle>/live/<run>/stdin.log   engine commands Basalt sent (PROMPT announces body size)
  <oracle>/live/<run>/stdout.log  engine replies, incl. "PROMPT <handle> <ntok>"
  <oracle>/http/<dir>/req.json    recorded POST bodies

A POST counts as /v1/chat/completions when req.json has a "messages" list
(the http tee records every POST but not its path; a chat-completions body
always carries "messages", the other recorded endpoint posts {"content": ...}).

Pairing: PROMPT commands in stdin order pair with the "PROMPT <handle> <n>"
replies in stdout order (the handle is what BGEN references as "#<handle>").
Each chat request, in time order, is matched with the earliest still-unpaired
PROMPT whose body contains the last message text of req.json. (Basalt may
process a later-arriving request first: session-title requests jump ahead of
the agent turn of the same session, so a plain in-order zip would mispair.)

Writes:
  <oracle>/pairs.jsonl             one line per request: request dir, PROMPT line,
                                   PROMPT body file, BGEN line, handle, status
  <oracle>/bodies/prompt-<handle>.body   exact PROMPT body bytes

Prints "pairs ok / pairs failed" and the failure reasons.
"""

import json
import os
import re
import sys

KNOWN_CMDS = (b"PROMPT", b"PMATCH", b"BGEN", b"BT", b"BDONE", b"BSTOP",
              b"PFREE", b"STATS", b"XSLOT", b"XMAP", b"XGAP")


def parse_stdin(data: bytes):
    """Split stdin.log into commands. A PROMPT line announces its body size;
    read exactly that many bytes after the line. Returns a list of dicts:
    {offset, kind, line, body} where body is None for non-PROMPT commands."""
    cmds = []
    pos = 0
    while pos < len(data):
        nl = data.find(b"\n", pos)
        if nl == -1:
            # trailing bytes without newline: treat as a final line
            line = data[pos:]
            pos = len(data)
        else:
            line = data[pos:nl]
            pos = nl + 1
        if not line:
            continue
        if line.startswith(b"PROMPT "):
            parts = line.split(b" ", 2)
            nbytes = int(parts[1])
            if nl == -1:
                raise ValueError("PROMPT line without newline at offset %d" % pos)
            body = data[pos:pos + nbytes]
            if len(body) != nbytes:
                raise ValueError("PROMPT at offset %d announced %d bytes, file has %d"
                                 % (nl, nbytes, len(body)))
            # sanity: the byte right after the body must start the next command
            after = pos + nbytes
            if after < len(data) and not any(
                    data[after:after + len(k) + 1] == k + b" " for k in KNOWN_CMDS):
                print("WARNING: PROMPT body at offset %d is not followed by a "
                      "known command (next bytes: %r)" % (nl, data[after:after + 12]),
                      file=sys.stderr)
            cmds.append({"offset": nl, "kind": b"PROMPT", "line": line, "body": body})
            pos = after
            continue
        cmds.append({"offset": nl, "kind": line.split(b" ", 1)[0], "line": line,
                     "body": None})
    return cmds


def parse_stdout_replies(data: bytes):
    """Reply lines 'PROMPT <handle> <ntok>' in order."""
    out = []
    for m in re.finditer(rb"(?m)^PROMPT (\d+) (\d+)\s*$", data):
        out.append((int(m.group(1)), int(m.group(2))))
    return out


def last_message_text(req: dict):
    """Text of the last message. Returns (ok, text_or_parts, note)."""
    msgs = req.get("messages")
    if not isinstance(msgs, list) or not msgs:
        return False, None, "no messages"
    last = msgs[-1]
    c = last.get("content")
    if isinstance(c, str):
        return True, [c], None
    if isinstance(c, list):
        parts = [p.get("text") for p in c
                 if isinstance(p, dict) and p.get("type") == "text"
                 and isinstance(p.get("text"), str)]
        if not parts:
            return False, None, "last message content list has no text parts"
        return True, parts, None
    return False, None, "last message content is %s" % type(c).__name__


def main():
    if len(sys.argv) != 2:
        print(__doc__.strip().splitlines()[0], file=sys.stderr)
        return 2
    oracle = sys.argv[1].rstrip("/")
    live = os.path.join(oracle, "live")
    runs = sorted(d for d in os.listdir(live)
                  if os.path.isdir(os.path.join(live, d)))
    if len(runs) != 1:
        print("expected exactly one live run under %s, found %d" % (live, len(runs)),
              file=sys.stderr)
        return 1
    run = os.path.join(live, runs[0])
    stdin_data = open(os.path.join(run, "stdin.log"), "rb").read()
    stdout_data = open(os.path.join(run, "stdout.log"), "rb").read()

    cmds = parse_stdin(stdin_data)
    prompts = [c for c in cmds if c["kind"] == b"PROMPT"]
    bgens = [c for c in cmds if c["kind"] == b"BGEN"]
    replies = parse_stdout_replies(stdout_data)
    print("stdin commands: %d (PROMPT %d, BGEN %d); stdout PROMPT replies: %d"
          % (len(cmds), len(prompts), len(bgens), len(replies)))
    if len(prompts) != len(replies):
        print("FATAL: %d PROMPT commands but %d replies" % (len(prompts), len(replies)),
              file=sys.stderr)
        return 1

    # handle per prompt, by order; sanity: handles must be 1..N in order
    bodies_dir = os.path.join(oracle, "bodies")
    os.makedirs(bodies_dir, exist_ok=True)
    pairs_prompts = []
    for i, (p, (handle, ntok)) in enumerate(zip(prompts, replies)):
        if handle != i + 1:
            print("WARNING: PROMPT #%d got handle %d (expected %d)" % (i + 1, handle, i + 1),
                  file=sys.stderr)
        body_file = "bodies/prompt-%02d.body" % handle
        with open(os.path.join(oracle, body_file), "wb") as f:
            f.write(p["body"])
        pairs_prompts.append({"handle": handle, "ntok": ntok, "cmd": p,
                              "body_file": body_file})

    # BGEN per handle: every BGEN line ends with "#<handle>"
    bgen_by_handle = {}
    for b in bgens:
        m = re.search(rb"#(\d+)\s*$", b["line"])
        if not m:
            print("WARNING: BGEN without #ref at offset %d: %.80r" % (b["offset"], b["line"]),
                  file=sys.stderr)
            continue
        h = int(m.group(1))
        if h in bgen_by_handle:
            print("WARNING: two BGENs reference handle %d" % h, file=sys.stderr)
        bgen_by_handle[h] = b["line"]

    # requests in time order
    http_root = os.path.join(oracle, "http")
    reqs = []
    skipped = []
    for d in sorted(os.listdir(http_root)):
        p = os.path.join(http_root, d)
        if not os.path.isdir(p):
            continue
        try:
            tj = json.load(open(os.path.join(p, "t.json")))
            start = tj.get("start_epoch", 0.0)
        except Exception:
            start = 0.0
        try:
            req = json.load(open(os.path.join(p, "req.json")))
        except Exception as e:
            skipped.append((d, "req.json unreadable: %s" % e))
            continue
        if isinstance(req.get("messages"), list):
            reqs.append((start, d, req))
        else:
            skipped.append((d, "POST without messages (keys: %s)" % sorted(req.keys())))
    reqs.sort(key=lambda t: t[0])
    print("http dirs: %d chat-completions requests, %d other POSTs skipped"
          % (len(reqs), len(skipped)))
    for d, why in skipped:
        print("  skipped %s: %s" % (d, why))

    # pair each request with the earliest unpaired PROMPT whose body contains
    # the last message text
    results = []
    taken = set()
    for start, d, req in reqs:
        ok, parts, note = last_message_text(req)
        entry = {"request_dir": "http/" + d, "handle": None,
                 "prompt_line": None, "prompt_body_file": None, "bgen_line": None,
                 "status": "failed", "reason": None}
        if not ok:
            entry["reason"] = note
            results.append(entry)
            continue
        texts = [t.encode("utf-8") for t in parts if t]
        if not texts:
            entry["reason"] = "last message text is empty"
            results.append(entry)
            continue
        matched = None
        for pp in pairs_prompts:
            if pp["handle"] in taken:
                continue
            if all(t in pp["cmd"]["body"] for t in texts):
                matched = pp
                break
        if matched is None:
            entry["reason"] = ("last message text found in no remaining PROMPT body "
                               "(%d bytes searched over %d prompts)"
                               % (len(texts[0]), len(pairs_prompts)))
            results.append(entry)
            continue
        taken.add(matched["handle"])
        h = matched["handle"]
        bgen = bgen_by_handle.get(h)
        if bgen is None:
            entry["reason"] = "PROMPT handle %d has no BGEN referencing it" % h
            entry["handle"] = h
            entry["prompt_line"] = matched["cmd"]["line"].decode("utf-8", "replace")
            entry["prompt_body_file"] = matched["body_file"]
            results.append(entry)
            continue
        entry.update({"handle": h,
                      "prompt_line": matched["cmd"]["line"].decode("utf-8", "replace"),
                      "prompt_body_file": matched["body_file"],
                      "bgen_line": bgen.decode("utf-8", "replace"),
                      "status": "ok", "reason": None})
        results.append(entry)

    ok_n = sum(1 for r in results if r["status"] == "ok")
    fail_n = len(results) - ok_n
    with open(os.path.join(oracle, "pairs.jsonl"), "w", encoding="utf-8") as f:
        for r in results:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")
    print("pairs ok: %d" % ok_n)
    print("pairs failed: %d" % fail_n)
    for r in results:
        if r["status"] != "ok":
            print("  FAILED %s: %s" % (r["request_dir"], r["reason"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())