#!/usr/bin/env python3
"""E4c-1: the replay engine — a stdlib-only test double for the Basalt engine.

Started like the real engine: prints the startup lines recorded at the top of
the oracle-2 live stdout.log up to and including READY, then loops on stdin
speaking the slot protocol (scratch/e4/notes-e4c1.md):

  PROMPT <nbytes> plain=... cut=...  + body
      finds the pair whose recorded PROMPT line + body is byte-identical,
      assigns a new handle, prints the recorded reply with the handle
      rewritten ("PROMPT <handle> <ntok>").
  PMATCH <handle>
      prints the pair's next recorded PMATCH reply, handle rewritten.
  BGEN 0 <left> ... #<handle>
      prints the pair's prompt-phase lines (RESUME, REUSED, DONE), then
      "BADM 0 2" — the request's BADM: from here on the run is decoding —
      then its engine lines (BT, BP, BDONE ...) with handle/slot rewritten.
      With --drip-ms the generation lines are released one per interval, so
      a BSTOP can catch the run mid-stream. With --prefill-ms N the BADM
      and the first generation line wait N ms after the prompt-phase lines,
      so a cancel can catch a run in prefill.
  STOP
      cancels the request that is still in prefill: the printer stops before
      the BADM and the engine prints "BADM 0 0" with no BDONE — the E5
      recording's cancel during prefill. A STOP at any other time is
      ignored: the real engine's stop flag belongs to one request and is
      cleared at the next PROMPT, so a late STOP never cancels the next
      request.
  BSTOP 0
      if the run is decoding (its BADM is in) and generation lines are still
      pending for slot 0, prints a BDONE with finish "cancelled" in the
      recorded format and stops the run; otherwise prints nothing — a BSTOP
      during prefill does not end the run.
  PFREE <handle>
      forgets the handle.
  QUIT
      ends the process. Anything else (STATS, ...) prints nothing.

With --die-after N the process exits with code 3 when the Nth BGEN arrives.

With --err-on-bgen N the Nth BGEN is answered with an "ERR ..." line instead
of a reply (the E5h test: the driver ends that request and the next works).

With --err-on-bstop N the Nth BSTOP is answered with an "ERR ..." line instead
of the cancelled BDONE that would have closed the run (the drain test: the
driver ends the drain after a client left on the engine's error, and the next
request works).

Unknown PROMPT body: prints "PROMPT ERR unknown" on stdout and logs it on
stderr. Never prints anything else.

Usage:
  replay_engine.py --oracle scratch/e4/oracle-2 [--stdin-log PATH]
                   [--drip-ms FLOAT] [--prefill-ms FLOAT] [--die-after N]
                   [--err-on-bgen N] [--err-on-bstop N]
"""

import argparse
import hashlib
import json
import os
import re
import sys
import threading
import time


def log(msg):
    print(msg, file=sys.stderr, flush=True)


def parse_stdin_commands(data):
    """Split a stdin.log byte stream into commands, exactly as
    tools/pair_recordings.py does: a PROMPT line announces its body size and
    the body follows the line's newline. Returns [{kind, line, body}]."""
    cmds = []
    pos = 0
    while pos < len(data):
        nl = data.find(b"\n", pos)
        if nl == -1:
            line = data[pos:]
            pos = len(data)
            if not line:
                continue
            cmds.append({"kind": line.split(b" ", 1)[0], "line": line, "body": None})
            continue
        line = data[pos:nl]
        pos = nl + 1
        if not line:
            continue
        if line.startswith(b"PROMPT "):
            nbytes = int(line.split(b" ", 2)[1])
            body = data[pos:pos + nbytes]
            if len(body) != nbytes:
                raise ValueError("PROMPT announced %d bytes, stream has %d"
                                 % (nbytes, len(body)))
            cmds.append({"kind": b"PROMPT", "line": line, "body": body})
            pos += nbytes
            continue
        cmds.append({"kind": line.split(b" ", 1)[0], "line": line, "body": None})
    return cmds


def live_run(oracle):
    live = os.path.join(oracle, "live")
    runs = sorted(d for d in os.listdir(live) if os.path.isdir(os.path.join(live, d)))
    if len(runs) != 1:
        raise SystemExit("expected exactly one live run under %s, found %d"
                         % (live, len(runs)))
    return os.path.join(live, runs[0])


def load_pairs(oracle, run):
    """{(prompt_line, body): pair} for every pair with a recorded PROMPT body.

    The body files were written by zipping the recorded stdin PROMPT commands
    with the stdout PROMPT replies in order (tools/pair_recordings.py), so the
    same zip recovers each pair's exact recorded PROMPT line + body."""
    stdin_data = open(os.path.join(run, "stdin.log"), "rb").read()
    stdout_lines = open(os.path.join(run, "stdout.log"), "rb").read() \
        .decode("utf-8", "replace").split("\n")
    replies = [(int(m.group(1)), int(m.group(2)))
               for m in (re.match(r"^PROMPT (\d+) (\d+)$", l) for l in stdout_lines) if m]
    prompts = [c for c in parse_stdin_commands(stdin_data) if c["kind"] == b"PROMPT"]
    if len(prompts) != len(replies):
        raise SystemExit("%d PROMPT commands but %d replies" % (len(prompts), len(replies)))

    recs = [json.loads(l) for l in
            open(os.path.join(oracle, "pairs.jsonl"), encoding="utf-8") if l.strip()]
    by_handle = {r["handle"]: r for r in recs}

    pairs = {}
    for p, (handle, ntok) in zip(prompts, replies):
        rec = by_handle.get(handle)
        if rec is None:
            raise SystemExit("handle %d from stdin has no pair in pairs.jsonl" % handle)
        body_path = os.path.join(oracle, "bodies", "prompt-%d.body" % handle)
        body = open(body_path, "rb").read()
        if body != p["body"]:
            raise SystemExit("body mismatch for handle %d" % handle)
        # run_lines: PMATCH replies first, then RESUME/REUSED (the pairing
        # tool keeps them in log order); engine_lines: DONE, BT, BP, BDONE.
        pmatch = [l for l in rec["run_lines"] if l.startswith("PMATCH ")]
        rest = [l for l in rec["run_lines"] if not l.startswith("PMATCH ")]
        pairs[(p["line"], p["body"])] = {
            "handle": handle,
            "prompt_reply": rec["prompt_reply"],   # "PROMPT <h> <ntok>"
            "prompt_ntok": ntok,
            "pmatch_replies": pmatch,
            "resume_reused": rest,
            "engine_lines": rec["engine_lines"],
        }
    return pairs


def rewrite_handle(line, new_handle):
    """Rewrite the handle in a PROMPT/PMATCH reply line."""
    f = line.split(" ", 2)
    f[1] = str(new_handle)
    return " ".join(f)


class Pair:
    """One in-flight request: the recorded lines it will replay."""

    def __init__(self, rec, new_handle):
        self.new_handle = new_handle
        self.pmatch_queue = [rewrite_handle(l, new_handle) for l in rec["pmatch_replies"]]
        # RESUME/REUSED carry the reused count, not a handle: verbatim
        self.preamble = list(rec["resume_reused"])
        self.engine_lines = list(rec["engine_lines"])
        reply = rec["prompt_reply"].split(" ")
        self.prompt_reply = "PROMPT %d %s" % (new_handle, reply[2])
        # generation state (slot 0)
        self.pending = []          # generation lines not yet printed
        self.tokens_printed = 0    # BT ids printed so far
        self.thread = None
        self.stop = threading.Event()    # BSTOP received: end the run now
        self.cancel = threading.Event()  # STOP received in prefill: end early
        self.badm_sent = False     # the request's BADM 0 2 is out: decoding
        self.running = False       # a generation is in flight
        self.bgen_at = None


class Engine:
    def __init__(self, pairs, stdin_log, drip_ms, prefill_ms=0.0, die_after=0,
                 err_on_bgen=0, err_on_bstop=0):
        self.pairs = pairs
        self.stdin_log = stdin_log
        self.drip_ms = drip_ms
        self.prefill_ms = prefill_ms
        self.die_after = die_after
        self.err_on_bgen = err_on_bgen
        self.err_on_bstop = err_on_bstop
        self.bgen_seen = 0
        self.bstop_seen = 0
        self.next_handle = 1
        self.live = {}          # handle -> Pair
        self.lock = threading.Lock()

    # -- stdin logging: same format as the recorded stdin.log --------------
    def log_cmd(self, line, body):
        if self.stdin_log is None:
            return
        self.stdin_log.write(line)
        self.stdin_log.write(b"\n")
        if body is not None:
            self.stdin_log.write(body)
        self.stdin_log.flush()

    # -- startup -----------------------------------------------------------
    def print_startup(self, run):
        lines = open(os.path.join(run, "stdout.log"), "rb").read() \
            .decode("utf-8", "replace").split("\n")
        for l in lines:
            print(l, flush=True)
            if l.startswith("READY "):
                return
        raise SystemExit("no READY line in the recorded stdout.log")

    # -- drip printer: releases generation lines one per drip interval -----
    def printer(self, pair):
        if self.prefill_ms:
            # The prefill wait: no BADM and no generation line before it ends.
            # A STOP during the wait ends the run at once — on_stop prints
            # "BADM 0 0" with no BDONE (the E5 recording's cancel during
            # prefill). A BSTOP during the wait is ignored: the request is
            # not decoding yet.
            if pair.cancel.wait(self.prefill_ms / 1000.0):
                return
        while not pair.stop.is_set():
            with self.lock:
                if pair.stop.is_set():
                    break
                if not pair.badm_sent:
                    # The request's BADM: from here on the run is decoding,
                    # so a cancel writes BSTOP, not STOP. Set under the lock:
                    # on_stop can then never print BADM 0 0 for this run. A
                    # STOP that raced the prefill wait ends here instead.
                    if pair.cancel.is_set():
                        break
                    pair.badm_sent = True
                    print("BADM 0 2", flush=True)
                if not pair.pending:
                    pair.running = False
                    break
                # pop + print under the lock: a BSTOP can never see a state
                # between the two
                line = pair.pending.pop(0)
                if line.startswith("BT "):
                    pair.tokens_printed += len(line.split()) - 2
                print(line, flush=True)
            if self.drip_ms:
                time.sleep(self.drip_ms / 1000.0)

    # -- commands ----------------------------------------------------------
    def on_prompt(self, line, body):
        pair_rec = self.pairs.get((line, body))
        if pair_rec is None:
            print("PROMPT ERR unknown", flush=True)
            log("unknown PROMPT body: %d bytes, sha256 %s"
                % (len(body), hashlib.sha256(body).hexdigest()[:16]))
            return
        pair = Pair(pair_rec, self.next_handle)
        self.next_handle += 1
        self.live[pair.new_handle] = pair
        print(pair.prompt_reply, flush=True)

    def on_pmatch(self, line):
        h = int(line.split()[1])
        pair = self.live.get(h)
        if pair is None:
            log("PMATCH for unknown handle %d" % h)
            return
        if not pair.pmatch_queue:
            log("PMATCH %d: no recorded reply left" % h)
            return
        print(pair.pmatch_queue.pop(0), flush=True)

    def on_bgen(self, line):
        m = re.search(r"#(\d+)\s*$", line)
        if not m:
            log("BGEN without #handle: %s" % line)
            return
        pair = self.live.get(int(m.group(1)))
        if pair is None:
            log("BGEN for unknown handle %s" % line)
            return
        pair.bgen_at = time.monotonic()
        # prompt-phase lines first, always immediately (RESUME, REUSED, DONE):
        # the prompt phase is over when the engine answers, so a cancel can
        # never leave ChatStream without the block's DONE line
        head = pair.preamble + [pair.engine_lines[0]]
        tail = pair.engine_lines[1:]   # BT/BP lines, closed by BDONE
        for l in head:
            print(l, flush=True)
        if self.drip_ms or self.prefill_ms:
            pair.pending = tail
            pair.running = True
            pair.thread = threading.Thread(target=self.printer, args=(pair,),
                                           daemon=True)
            pair.thread.start()
        else:
            # Sync mode: the BADM goes out right after the prompt-phase lines
            # and before the first generation line, the real order (oracle-2:
            # DONE, BADM 0 2, BT ...). The run is decoding from here on.
            pair.badm_sent = True
            print("BADM 0 2", flush=True)
            for l in tail:
                if l.startswith("BT "):
                    pair.tokens_printed += len(l.split()) - 2
                print(l, flush=True)
            pair.running = False

    def on_stop(self):
        # STOP (no slot): cancels the request that is still in prefill — the
        # printer stops before the BADM and the run ends with "BADM 0 0",
        # no BDONE (the E5 recording). A STOP at any other time is ignored:
        # the real engine's stop flag belongs to one request and is cleared
        # at the next PROMPT (request_parse.cpp), so a late STOP can never
        # cancel the next request.
        with self.lock:
            pair = next((p for p in self.live.values()
                         if p.running and not p.badm_sent), None)
            if pair is None:
                return
            pair.cancel.set()
        if pair.thread is not None:
            pair.thread.join()
        with self.lock:
            pair.pending = []
            pair.running = False
            print("BADM 0 0", flush=True)

    def on_bstop(self):
        # BSTOP 0: if the slot is decoding (its BADM is in) and still has
        # pending generation lines, close the run with a cancelled BDONE in
        # the recorded format and stop. A BSTOP during prefill does not end
        # the run (the request is not decoding: the driver sends STOP there).
        self.bstop_seen += 1
        with self.lock:
            pair = next((p for p in self.live.values()
                         if p.running and p.badm_sent), None)
            if pair is None:
                return
            pair.stop.set()
        if pair.thread is not None:
            pair.thread.join()
        with self.lock:
            if pair.pending:
                if self.err_on_bstop and self.bstop_seen == self.err_on_bstop:
                    # Test flag: the engine answers this BSTOP with an ERR
                    # line instead of the cancelled BDONE — the driver's
                    # drain after a client left must end on it too.
                    log("replay engine: err-on-bstop %d reached, answering ERR"
                        % self.err_on_bstop)
                    print("ERR BSTOP: forced error for the test", flush=True)
                else:
                    ms = (time.monotonic() - pair.bgen_at) * 1000.0 if pair.bgen_at else 0.0
                    print("BDONE 0 %d cancelled %.1f 0 0 0 0 0 0 0"
                          % (pair.tokens_printed, ms), flush=True)
                pair.pending = []
            pair.running = False

    def on_pfree(self, line):
        self.live.pop(int(line.split()[1]), None)

    # -- main loop ---------------------------------------------------------
    def run(self, run):
        self.print_startup(run)
        stdin = sys.stdin.buffer
        while True:
            line = stdin.readline()
            if not line:
                break  # EOF
            if line.startswith(b"PROMPT "):
                nbytes = int(line.split(b" ", 2)[1])
                body = stdin.read(nbytes)
                if len(body) != nbytes:
                    log("PROMPT announced %d bytes, got %d (EOF)" % (nbytes, len(body)))
                    break
                self.log_cmd(line.rstrip(b"\n"), body)
                self.on_prompt(line.rstrip(b"\n"), body)
                continue
            cmd_line = line.rstrip(b"\n")
            if not cmd_line:
                continue
            self.log_cmd(cmd_line, None)
            kind = cmd_line.split(b" ", 1)[0]
            if kind == b"PMATCH":
                self.on_pmatch(cmd_line.decode())
            elif kind == b"BGEN":
                self.bgen_seen += 1
                if self.die_after and self.bgen_seen == self.die_after:
                    log("replay engine: die-after %d reached, exiting 3"
                        % self.die_after)
                    sys.stdout.flush()
                    sys.exit(3)
                if self.err_on_bgen and self.bgen_seen == self.err_on_bgen:
                    # E5h: the engine answers this BGEN with an ERR line
                    # instead of a reply — the driver must end the request.
                    handle = cmd_line.decode().split("#")[-1].strip() or "?"
                    log("replay engine: err-on-bgen %d reached, answering ERR"
                        % self.err_on_bgen)
                    print("ERR BGEN %s: forced error for the test" % handle,
                          flush=True)
                    continue
                self.on_bgen(cmd_line.decode())
            elif kind == b"BSTOP":
                self.on_bstop()
            elif kind == b"STOP":
                self.on_stop()
            elif kind == b"PFREE":
                self.on_pfree(cmd_line.decode())
            elif kind == b"QUIT":
                break
            else:
                pass  # STATS and anything else: never print anything else
        # let any drip printer finish before exiting
        for p in self.live.values():
            p.stop.set()
            p.cancel.set()
            if p.thread is not None:
                p.thread.join()


def main():
    ap = argparse.ArgumentParser(description="E4c-1 replay engine")
    ap.add_argument("--oracle", required=True,
                    help="oracle dir with pairs.jsonl, bodies/ and live/")
    ap.add_argument("--stdin-log", default=None,
                    help="file receiving every stdin command in the recorded format")
    ap.add_argument("--drip-ms", type=float, default=0.0,
                    help="release BGEN generation lines one per this many ms "
                         "(0 = all at once)")
    ap.add_argument("--prefill-ms", type=float, default=0.0,
                    help="wait this many ms after BGEN before the BADM and "
                     "the first generation line (0 = today's behaviour); a "
                     "STOP during the wait ends the run at once with BADM "
                     "0 0 and no BDONE")
    ap.add_argument("--die-after", type=int, default=0,
                    help="exit with code 3 when the Nth BGEN arrives "
                         "(0 = never)")
    ap.add_argument("--err-on-bgen", type=int, default=0,
                    help="answer the Nth BGEN with an 'ERR ...' line instead "
                         "of a reply (0 = never): the E5h test of the driver "
                         "ending a request on an engine error")
    ap.add_argument("--err-on-bstop", type=int, default=0,
                    help="answer the Nth BSTOP with an 'ERR ...' line instead "
                         "of the cancelled BDONE that would have closed the "
                         "run (0 = never): the driver's drain after a client "
                         "left ends on the engine's error")
    args = ap.parse_args()

    oracle = args.oracle.rstrip("/")
    run = live_run(oracle)
    pairs = load_pairs(oracle, run)
    log("replay engine: %d pairs loaded, drip_ms=%g prefill_ms=%g die_after=%d err_on_bgen=%d err_on_bstop=%d"
        % (len(pairs), args.drip_ms, args.prefill_ms, args.die_after, args.err_on_bgen,
           args.err_on_bstop))

    stdin_log = open(args.stdin_log, "wb") if args.stdin_log else None
    engine = Engine(pairs, stdin_log, args.drip_ms, args.prefill_ms,
                    args.die_after, args.err_on_bgen, args.err_on_bstop)
    try:
        engine.run(run)
    finally:
        if stdin_log is not None:
            stdin_log.close()


if __name__ == "__main__":
    main()
