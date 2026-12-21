#!/usr/bin/env python3
"""A fake Basalt engine: records what the serve server writes to a real engine's stdin (E4-0).

Modes, decided by argv (the server probes before it serves):
  --list-flags   print the engine flags this build accepts, exit 0. The set excludes --grammar on
                 purpose: without it the server sends no --grammar engine word and puts no grammar
                 key on the GENT lines, which keeps the recording to the prompt bytes themselves.
  --gpu-plan     print a one-card plan as the last stdout line, exit 0 (check_model reads
                 plan["devices"]; one card keeps the server from adding an empty --gpu "" argument).
  otherwise      the engine loop (--serve): INFO text_prompt=1, READY <ctx> stop, then the request
                 protocol on stdin. No batch_slots, so the server stays on the solo path: every
                 text request arrives as one GENT line.

Request protocol (serve mode):
  GENT <max_new>[k=v ...] <nbytes>[ plain=...][ cut=...]\\n<body>
      read exactly nbytes of body, then answer `T <id>` for each reply token id and
      `DONE <n_ids> <nbytes> 1.0 1.0 stop`. prompt_tokens is the body byte count: a
      deterministic stand-in, since a fake engine cannot count tokens.
  GEN/GENI       the id path (only reached if text_prompt is missing); answered like GENT
                 without parsing the ids, so a request never hangs.
  STOP           the server gave up on the request: answer `DONE 0 <last_nbytes> 1.0 1.0 stop`.
  QUIT           exit 0.
  STATS and any other line: ignored.

Environment:
  FAKE_ENGINE_LOG      append every stdin byte, unchanged, to this file (binary).
  FAKE_ENGINE_REPLIES  JSON-lines file of {"ids": [...]}; the ids cycle, one reply per request.
                       Absent or unreadable: a fixed small reply, enough to keep the protocol moving.
  FAKE_ENGINE_TOKEN_DELAY_MS  sleep this many ms after each "T" line (default 0: instant, the
                       behavior before this variable existed). With a delay > 0, a STOP that
                       arrives during generation stops the tokens at once and gets its DONE line,
                       exactly like the main loop's STOP handler.
"""
from __future__ import annotations

import json
import os
import select
import sys
import time

# The engine flags of data/flags.toml's [engine] section, minus --grammar (see the module docstring).
ENGINE_FLAGS = """
expert-profile tokens tokens-file ple-io ple-row-cache ple-inflight ple-delay-us kv kv-resident exp
gpu gpu-mode gpu-share plan-reclaim-mib mtp-window eos-ids prompt-cache-root stall-seconds max-new
max-context rope-scaling rope-scale rope-freq-base rope-freq-scale yarn-orig-ctx yarn-ext-factor
yarn-attn-factor yarn-beta-fast yarn-beta-slow seed top-k top-p temperature dump-residual
dump-routing no-capture no-prompt-skip prompt-cache checkpoint-pool-mib conversation-cache-mib
conversation-cache-prefault-mib conversation-cache-slots conversation-cache-min-free-mib
ram-reserve-mib conversation-cache-min-tokens conversation-idle-seconds
conversation-cache-disk-min-tokens conversation-cache-disk-mib conversation-cache-disk-queue-mib
conversation-cache-eviction conversation-cache-dir vram-elastic vram-segment-mib max-running
prompt-cache-every turn-token tail-role-token short-read suffix-draft spec drafter dmtp-weights
draft-vocab draft-experts relaxed-drafting route-tail-skip route-prior script-filter more-samplers
kv-pool mtp-max-t control-vector-scaled control-vector control-vector-layer-range cvec-mode cvec-dir
prefill no-pool dump-mixed dump-final-r stage-timing graph-only gpu-only-full stats profile
wait-stats gap-warnings trace-ring trace-dir trace-gap-ms decode-timing draft-log
force-zero-doorbell ppl-base ppl-out gpu-stages expert-profile-save expert-profile-save-every
expert-cache vram-reserve-mib peer-exclusive no-prompt-split peer-reserve-mib adapt-every
adapt-decay prefill-cpu-share adapt-swaps peer-adapt-swaps pool-workers pool-affinity mmap-experts
shared-expert-arena resident-cpu-experts resident-experts resident-budget-gib diag-drafter-gpu
diag-dump diag-fixed-experts diag-gpu-cut diag-gpu-ref diag-gpu-trace diag-logits
diag-main-card-bits diag-rows diag-teacher diag-sleep-refuse diag-tier-ram diag-tier-vram
diag-tree-verify image image-at image-pad-id prefill-until spec-corrupt spec-oracle model serve
""".split()

PLAN = {"devices": ["0"], "cards": [{"smi": 0, "vram_mib": 0}], "mode": "single",
        "shares": ["1"], "notes": [], "warning": None, "spec": None, "kv": None}

DEFAULT_REPLY = [1, 2, 3]


def say(line: str) -> None:
    sys.stdout.write(line + "\n")
    sys.stdout.flush()


def flag_value(argv: list[str], name: str) -> str | None:
    for i, word in enumerate(argv):
        if word == name and i + 1 < len(argv):
            return argv[i + 1]
        if word.startswith(name + "="):
            return word.split("=", 1)[1]
    return None


def list_flags() -> int:
    print(" ".join("--" + f for f in ENGINE_FLAGS))
    return 0


def gpu_plan() -> int:
    print(json.dumps(PLAN))
    return 0


def load_replies(path: str | None) -> list[list[int]]:
    if not path:
        return [DEFAULT_REPLY]
    try:
        replies = [json.loads(line)["ids"] for line in open(path, encoding="utf-8") if line.strip()]
    except (OSError, ValueError, KeyError) as e:
        print(f"[fake-engine] cannot read {path} ({e}); using the default reply", file=sys.stderr, flush=True)
        return [DEFAULT_REPLY]
    return [r for r in replies if r] or [DEFAULT_REPLY]


def serve() -> int:
    log_path = os.environ.get("FAKE_ENGINE_LOG")
    log = open(log_path, "ab") if log_path else None
    replies = load_replies(os.environ.get("FAKE_ENGINE_REPLIES"))
    delay_s = float(os.environ.get("FAKE_ENGINE_TOKEN_DELAY_MS") or 0) / 1000.0
    state = {"i": 0, "nbytes": 0}

    def read_line() -> bytes | None:
        data = sys.stdin.buffer.readline()
        if log and data:
            log.write(data)
            log.flush()
        return data or None

    def read_body(n: int) -> bytes:
        data = sys.stdin.buffer.read(n) if n else b""
        if log and data:
            log.write(data)
            log.flush()
        return data

    def stop_pending() -> bool:
        """True when a STOP line waits on stdin; logs it like read_line does.
        Consulted only while a token delay is set, so the default stays instant."""
        if delay_s <= 0 or not select.select([sys.stdin], [], [], 0)[0]:
            return False
        data = sys.stdin.buffer.readline()
        if log and data:
            log.write(data)
            log.flush()
        return data.decode("utf-8", "replace").rstrip("\r\n") == "STOP"

    def answer(nbytes: int) -> None:
        ids = replies[state["i"] % len(replies)]
        state["i"] += 1
        state["nbytes"] = nbytes
        for token in ids:
            if stop_pending():                       # the server gave up: stop tokens at once
                say(f"DONE 0 {nbytes} 1.0 1.0 stop")
                return
            say(f"T {token}")
            if delay_s > 0:
                time.sleep(delay_s)
        say(f"DONE {len(ids)} {nbytes} 1.0 1.0 stop")

    try:
        ctx = int(flag_value(sys.argv[1:], "--max-context") or 131072)
        say("INFO text_prompt=1")
        say(f"READY {ctx} stop")
        while True:
            line = read_line()
            if line is None:
                return 0                                   # the server closed stdin: end
            text = line.decode("utf-8", "replace").rstrip("\r\n")
            if text.startswith("GENT "):
                # <nbytes> is the last plain-number word of the header (the keys carry "=").
                nbytes = next(int(w) for w in reversed(text.split()) if w.isdigit())
                read_body(nbytes)
                answer(nbytes)
            elif text.startswith(("GEN ", "GENI ")):
                answer(0)
            elif text == "STOP":
                say(f"DONE 0 {state['nbytes']} 1.0 1.0 stop")
            elif text == "QUIT":
                return 0
            # STATS and anything else: nothing to answer.
    finally:
        if log:
            log.flush()
            log.close()


def main() -> int:
    argv = sys.argv[1:]
    if "--list-flags" in argv:
        return list_flags()
    if "--gpu-plan" in argv:
        return gpu_plan()
    return serve()


if __name__ == "__main__":
    sys.exit(main())
