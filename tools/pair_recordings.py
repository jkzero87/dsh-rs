#!/usr/bin/env python3
"""Pair recorded HTTP chat requests with the engine runs that served them.

Usage: pair_recordings.py <oracle-dir>        e.g. scratch/e4/oracle-2

Reads (never writes) the recordings:
  <oracle>/live/<run>/stdin.log   engine commands Basalt sent (PROMPT announces body size)
  <oracle>/live/<run>/stdout.log  engine replies: "PROMPT <handle> <ntok>", PMATCH,
                                  RESUME, REUSED, PP, DONE, BADM, BT/BP/BDONE, X*/INFO
  <oracle>/http/<dir>/req.json    recorded POST bodies
  <oracle>/http/<dir>/resp.raw    recorded response bodies

A POST counts as /v1/chat/completions when req.json has a "messages" list
(the http tee records every POST but not its path; a chat-completions body
always carries "messages", the other recorded endpoint posts {"content": ...}).

Pairing is by CONTENT, not by order (the engine may hold prompts out of HTTP
order: a large prompt can wait for KV room while a later, smaller one runs
first, and Basalt answers a held prompt with "PROMPT <handle> <ntok>" where
ntok is exactly the usage.prompt_tokens Basalt later reports):
  1. every "DONE" line in stdout anchors one engine run block. Backwards from
     it: the REUSED and RESUME lines of the run (PP progress lines passed
     through). Forwards: BADM/BWAIT/YIELDED/PMATCH passed through, BT/BP
     lines collected, the closing BDONE ends the block.
  2. a block's PROMPT reply is the one whose ntok equals the DONE line's
     prompt-token field, or (only when reused > 0, the engine respell path
     adds one) that field minus one. ntok values are distinct per run.
  3. an HTTP dir is matched to a block by: PROMPT-reply ntok ==
     usage.prompt_tokens, BDONE n == usage.completion_tokens, DONE prompt_ms
     == timings.prompt_ms, BDONE decode_ms == timings.predicted_ms, and
     BDONE decode_windows == timings.decode_windows.
Each pair record carries:
  * prompt_reply / prompt_ntok: the "PROMPT <handle> <ntok>" reply line, and ntok,
  * reused: the run's REUSED line value (== RESUME field 1 == DONE field 8),
  * run_lines: the run's PMATCH <handle> lines plus its RESUME/REUSED lines,
    in log order (PP progress and X*/INFO diagnostics are not recorded),
  * engine_lines: the run's DONE line, then its BT/BP lines, then its BDONE
    line, in log order. DONE is included because the finish chunk's timings
    (prompt_ms, read_ms) come from it; PP/BADM are skipped (progress and
    admission markers do not reach the SSE).
Each pair is marked complete (stream request AND resp.raw has "data: [DONE]"
AND the block closed with a BDONE) or cut (anything else: non-stream JSON
bodies never carry [DONE]), and carries the request's stream flag.

Writes:
  <oracle>/pairs.jsonl             one line per chat request: request_dir, handle,
                                   status, prompt_reply, prompt_ntok, reused,
                                   run_lines, engine_lines, complete, stream, reason
  <oracle>/bodies/prompt-<handle>.body   exact PROMPT body bytes (stdin commands
                                   zipped with stdout replies, which the engine
                                   answers one per command, in order)

Prints the counts line: complete, cut, stream=true, stream=false, failed,
pairs compared (= complete pairs; the SSE comparison test runs on those).
"""

import json
import os
import re
import sys

KNOWN_CMDS = (b"PROMPT", b"PMATCH", b"BGEN", b"BT", b"BDONE", b"BSTOP",
              b"PFREE", b"STATS", b"XSLOT", b"XMAP", b"XGAP")
DIAG_PREFIXES = ("INFO ", "CONV ", "XMAP ", "XSLOT ", "XGAP ", "VIDEO ",
                 "TRACE ", "CACHE ", "ENC ", "VRAM ", "auto")


def is_diag(line):
    return (not line.strip()) or line.startswith(DIAG_PREFIXES)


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


def parse_stdout_lines(data: bytes):
    return data.decode("utf-8", "replace").split("\n")


def parse_prompt_replies(lines):
    """[(line_idx, handle, ntok), ...] for every 'PROMPT <handle> <ntok>' reply."""
    out = []
    for i, l in enumerate(lines):
        m = re.match(r"^PROMPT (\d+) (\d+)$", l)
        if m:
            out.append((i, int(m.group(1)), int(m.group(2))))
    return out


def parse_pmatch_lines(lines):
    """handle -> [(line_idx, text), ...] for every 'PMATCH <handle> ...' line."""
    out = {}
    for i, l in enumerate(lines):
        m = re.match(r"^PMATCH (\d+)(?:\s|$)", l)
        if m:
            out.setdefault(int(m.group(1)), []).append((i, l))
    return out


def build_blocks(lines, replies):
    """One block per DONE line: backward walk for RESUME/REUSED, forward walk
    for BT/BP/BDONE. Then attach the PROMPT reply by ntok (exact, or ntok-1
    only when reused > 0). Returns (blocks, warnings)."""
    reply_by_ntok = {ntok: (idx, handle) for idx, handle, ntok in replies}
    blocks, warns = [], []
    done_idxs = [i for i, l in enumerate(lines) if l.startswith("DONE ")]
    for di in done_idxs:
        f = lines[di].split()
        b = {"done_idx": di, "done": f}
        # backward: REUSED / RESUME (PP/PL passed through, diagnostics skipped)
        j = di - 1
        while j >= 0:
            l = lines[j]
            if is_diag(l):
                j -= 1
                continue
            if l.startswith("REUSED "):
                b["reused_idx"], b["reused_line"] = j, l
                j -= 1
                continue
            if l.startswith("RESUME "):
                b["resume_idx"], b["resume_line"] = j, l
                j -= 1
                continue
            if l.startswith(("PP ", "PL ")):
                j -= 1
                continue
            break
        # forward: BADM/BWAIT/YIELDED/PMATCH passed through, BT/BP collected,
        # BDONE closes the block; any other protocol line ends the search
        toks, j = [], di + 1
        while j < len(lines):
            l = lines[j]
            if is_diag(l):
                j += 1
                continue
            if l.startswith("BT "):
                toks += [int(w) for w in l.split()[2:]]
                j += 1
                continue
            if l.startswith(("BP ", "BADM ", "BWAIT ", "YIELDED ", "PMATCH ")):
                j += 1
                continue
            if l.startswith("BDONE "):
                b["bdone_idx"], b["bdone"] = j, l
                break
            break
        b["toks"] = toks
        # attach the PROMPT reply
        done_ntok = int(f[2])
        reused = int(b["reused_line"].split()[1]) if "reused_line" in b else -1
        cands = []
        if done_ntok in reply_by_ntok:
            cands.append((done_ntok, reply_by_ntok[done_ntok]))
        if reused > 0 and done_ntok - 1 in reply_by_ntok:
            cands.append((done_ntok - 1, reply_by_ntok[done_ntok - 1]))
        if len(cands) != 1:
            warns.append("DONE at line %d (ntok %d, reused %d): %d PROMPT reply "
                         "candidates" % (di, done_ntok, reused, len(cands)))
            continue
        ntok, (ridx, handle) = cands[0]
        b["handle"], b["prompt_idx"], b["prompt_ntok"] = handle, ridx, ntok
        # sanity: BT id count == BDONE n; reused sources agree
        if "bdone" in b:
            n = int(b["bdone"].split()[2])
            if n != len(toks):
                warns.append("handle %d: BT ids %d != BDONE n %d" % (handle, len(toks), n))
        else:
            warns.append("handle %d: block has no BDONE (cut generation?)" % handle)
        if "reused_line" in b and "resume_line" in b:
            if int(f[8]) != reused or int(b["resume_line"].split()[1]) != reused:
                warns.append("handle %d: reused disagrees: REUSED %d RESUME %d DONE %d"
                             % (handle, reused, int(b["resume_line"].split()[1]), int(f[8])))
        blocks.append(b)
    return blocks, warns


def resp_facts(path):
    """(stream, usage, timings, finish, has_done_marker) from req.json+resp.raw,
    or None when the request is not a chat-completions POST."""
    req = json.load(open(os.path.join(path, "req.json")))
    if not isinstance(req.get("messages"), list) or not req["messages"]:
        return None
    stream_req = bool(req.get("stream"))
    raw = open(os.path.join(path, "resp.raw")).read()
    if '"object": "chat.completion.chunk"' in raw or raw.startswith("data:"):
        fin = us = None
        has_done = "data: [DONE]" in raw
        for l in raw.splitlines():
            if not l.startswith("data: ") or "[DONE]" in l:
                continue
            c = json.loads(l[6:])
            if c.get("choices") and c["choices"][0].get("finish_reason"):
                fin = c
            if c.get("choices") == [] and c.get("usage"):
                us = c["usage"]
        usage = us or (fin or {}).get("usage")
        timings = (fin or {}).get("timings")
        finish = (fin or {}).get("choices", [{}])[0].get("finish_reason")
        return (True, usage, timings, finish, has_done)
    j = json.loads(raw)
    usage, timings = j.get("usage"), j.get("timings")
    choices = j.get("choices") or [{}]
    return (False, usage, timings, choices[0].get("finish_reason"), False)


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
    lines = parse_stdout_lines(stdout_data)
    replies = parse_prompt_replies(lines)
    pmatch_by_handle = parse_pmatch_lines(lines)
    print("stdin commands: %d (PROMPT %d, BGEN %d); stdout: PROMPT replies %d, "
          "DONE blocks %d" % (len(cmds), len(prompts), len(bgens), len(replies),
                              sum(1 for l in lines if l.startswith("DONE "))))

    # bodies: the engine answers PROMPT commands one per command, in order
    bodies_dir = os.path.join(oracle, "bodies")
    os.makedirs(bodies_dir, exist_ok=True)
    if len(prompts) != len(replies):
        print("FATAL: %d PROMPT commands but %d replies" % (len(prompts), len(replies)),
              file=sys.stderr)
        return 1
    for p, (ridx, handle, ntok) in zip(prompts, replies):
        with open(os.path.join(bodies_dir, "prompt-%d.body" % handle), "wb") as f:
            f.write(p["body"])

    blocks, warns = build_blocks(lines, replies)
    for w in warns:
        print("WARNING: %s" % w, file=sys.stderr)
    bgen_handles = set()
    for b in bgens:
        m = re.search(rb"#(\d+)\s*$", b["line"])
        if m:
            bgen_handles.add(int(m.group(1)))
    for blk in blocks:
        if blk["handle"] not in bgen_handles:
            print("WARNING: handle %d has no BGEN referencing it" % blk["handle"],
                  file=sys.stderr)

    # HTTP dirs matched to blocks by content
    http_dir = os.path.join(oracle, "http")
    dirs = sorted(d for d in os.listdir(http_dir) if os.path.isdir(os.path.join(http_dir, d)))
    results, used = [], set()
    n_nonchat = 0
    for d in dirs:
        path = os.path.join(http_dir, d)
        facts = resp_facts(path)
        if facts is None:
            n_nonchat += 1
            continue
        stream, usage, timings, finish, has_done = facts
        if not usage or not timings:
            results.append({"request_dir": d, "status": "failed",
                            "reason": "response has no usage/timings"})
            continue
        hit = None
        for bi, blk in enumerate(blocks):
            if bi in used:
                continue
            if blk.get("prompt_ntok") != usage["prompt_tokens"]:
                continue
            if "bdone" not in blk:
                continue
            bd = blk["bdone"].split()
            f = blk["done"]
            if int(bd[2]) != usage["completion_tokens"]:
                continue
            if abs(float(f[3]) - timings["prompt_ms"]) > 0.05:
                continue
            if abs(float(bd[4]) - timings["predicted_ms"]) > 0.05:
                continue
            if timings.get("decode_windows") is not None and int(bd[7]) != timings["decode_windows"]:
                continue
            hit = bi
            break
        if hit is None:
            results.append({"request_dir": d, "status": "failed",
                            "reason": "no engine block matches usage %s/%s"
                                      % (usage.get("prompt_tokens"),
                                         usage.get("completion_tokens"))})
            continue
        used.add(hit)
        blk = blocks[hit]
        run_lines = []
        for idx, text in pmatch_by_handle.get(blk["handle"], []):
            run_lines.append((idx, text))
        if "resume_line" in blk:
            run_lines.append((blk["resume_idx"], blk["resume_line"]))
        if "reused_line" in blk:
            run_lines.append((blk["reused_idx"], blk["reused_line"]))
        run_lines.sort()
        engine_lines = []
        if "done_idx" in blk:
            engine_lines.append((blk["done_idx"], lines[blk["done_idx"]]))
        # BT/BP lines live between DONE and BDONE: rescan that span for order
        lo = blk["done_idx"] + 1
        hi = blk.get("bdone_idx", len(lines))
        for i in range(lo, hi):
            l = lines[i]
            if l.startswith(("BT ", "BP ")):
                engine_lines.append((i, l))
        if "bdone_idx" in blk:
            engine_lines.append((blk["bdone_idx"], lines[blk["bdone_idx"]]))
        engine_lines.sort()
        complete = stream and has_done and "bdone" in blk
        reason = ("ok" if complete else
                  "non-stream" if not stream else
                  "missing [DONE]" if not has_done else
                  "no BDONE")
        results.append({
            "request_dir": d,
            "status": "ok",
            "handle": blk["handle"],
            "prompt_reply": lines[blk["prompt_idx"]],
            "prompt_ntok": blk["prompt_ntok"],
            "reused": int(blk["reused_line"].split()[1]) if "reused_line" in blk else None,
            "run_lines": [t for _, t in run_lines],
            "engine_lines": [t for _, t in engine_lines],
            "complete": complete,
            "stream": stream,
            "reason": reason,
        })

    out_path = os.path.join(oracle, "pairs.jsonl")
    with open(out_path, "w") as f:
        for r in results:
            f.write(json.dumps(r, ensure_ascii=False) + "\n")

    ok = [r for r in results if r["status"] == "ok"]
    complete = [r for r in ok if r["complete"]]
    cut = [r for r in ok if not r["complete"]]
    fail_n = len(results) - len(ok)
    print("wrote %s: %d pairs (%d non-chat POSTs skipped)" % (out_path, len(ok), n_nonchat))
    print("counts: complete=%d cut=%d stream_true=%d stream_false=%d failed=%d compared=%d"
          % (len(complete), len(cut),
             sum(1 for r in ok if r["stream"]),
             sum(1 for r in ok if not r["stream"]),
             fail_n, len(complete)))
    for r in results:
        if r["status"] != "ok":
            print("  FAILED %s: %s" % (r["request_dir"], r["reason"]))
    return 0


if __name__ == "__main__":
    sys.exit(main())