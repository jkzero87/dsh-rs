#!/usr/bin/env python3
"""E4-0 recorder: Basalt's real server against the fake engine, dsh-rs requests over HTTP.

Starts `python -m serve.server` from ~/engines/basalt-0.9.0 on 127.0.0.1:8199 with the production
flags (from ~/bin/manifiestate_qwen4) except --vision, with --engine-bin tools/fake_engine.py, waits
for /health to report the model loaded, sends the recorded requests one by one with the dsh-rs
headers (crates/dsh-llm/src/client.rs:120-126, over a raw socket like the Rust client does), and
saves under scratch/e4/rec/:

  NNN.req.json    the request body, as sent
  NNN.stdin       the bytes the fake engine got for this request (its FAKE_ENGINE_LOG, segmented
                  by offset: the log is truncated at start, STATS lands before request 000, and a
                  request's GENT frame is fully appended before its first SSE byte is sent)
  NNN.reply.json  {"reply": index, "n_ids": count, "ids": [...]} — the reply the fake engine used
                  (it cycles scratch/e3/real.jsonl, so request k takes line k mod count)
  NNN.sse         the raw HTTP body of the answer

then stops only the server it started (SIGTERM; the server QUITs the engine and exits).

--serve-only: start the server, wait until ready, then keep it running until SIGTERM/SIGINT
(E4-httptee STEP 3 tests the HTTP tee in front of it; the default recording flow is unchanged).

Requests: scratch/engine-ab/req-E.json, req-N.json, req-S5.json, then 60 rebuilt from
scratch/engine-ab/runs/*/sessions with rebuild.py's load()/steps() — round-robin over the six
runs, ten steps each, one request per step.

The API key is read from ~/.config/llama/api_key and never printed. Port 8094 is never touched.
"""
from __future__ import annotations

import argparse
import json
import os
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(os.path.expanduser("~/dsh-rs"))
BASALT = Path(os.path.expanduser("~/engines/basalt-0.9.0"))
MODEL = "/home/jkzero/engines/basalt-qwen4/models/Qwen4-35B-A3B-NVFP4.basalt"
KEYFILE = Path(os.path.expanduser("~/.config/llama/api_key"))
FAKE = REPO / "tools" / "fake_engine.py"
REPLIES = REPO / "scratch" / "e3" / "real.jsonl"
AB = REPO / "scratch" / "engine-ab"
RUNS = ["A-1", "A-2", "A-3", "B-1", "B-2", "B-3"]
HOST, PORT = "127.0.0.1", 8199
SERVER_CMD = [str(BASALT / ".venv" / "bin" / "python"), "-m", "serve.server",
              "--model", MODEL,
              "--engine-bin", str(FAKE),
              "--alias", "qwen4-35b-a3b-nvfp4",
              "--max-context", "131072",
              "--kv", "int8",
              "--reasoning-effort", "medium",
              "--reasoning-budget-tokens", "16384",
              "--answer-room", "0",
              "--drafter", "dflash2",
              "--fit-max-tokens",
              "--max-running", "1",
              "--host", HOST,
              "--port", str(PORT),
              "--api-key-file", str(KEYFILE)]


def build_requests() -> list[tuple[str, bytes]]:
    """The three fixed bodies, then 60 rebuilt ones: round-robin over the six runs, ten steps each."""
    reqs: list[tuple[str, bytes]] = []
    for name in ("req-E.json", "req-N.json", "req-S5.json"):
        reqs.append((name, (AB / name).read_bytes()))
    sys.path.insert(0, str(AB))
    from rebuild import load, steps                      # scratch/engine-ab/rebuild.py
    assets = REPO / "crates" / "dsh-agent" / "src" / "assets"
    tools = json.load(open(assets / "tools.json", encoding="utf-8"))
    per_run = {r: steps(load(str(AB / "runs" / r / "sessions"))) for r in RUNS}
    for i in range(10):
        for r in RUNS:
            x = per_run[r][i]
            body = {"model": "qwen4-35b-a3b-nvfp4", "messages": x["msgs"], "stream": True,
                    "stream_options": {"include_usage": True}, "store": False,
                    "max_completion_tokens": 1000, "tools": tools, "reasoning_effort": "high"}
            reqs.append((f"runs/{r}/step{x['step']}",
                         json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")))
    return reqs


def load_replies() -> list[list[int]]:
    replies = [json.loads(line)["ids"] for line in open(REPLIES, encoding="utf-8") if line.strip()]
    if not replies:
        raise SystemExit(f"{REPLIES}: no replies")
    return replies


def _exchange(request: bytes, timeout: float) -> bytes:
    """Send one raw HTTP/1.1 request, read the whole answer to the connection close (Connection: close)."""
    s = socket.create_connection((HOST, PORT), timeout=10)
    s.settimeout(timeout)
    try:
        s.sendall(request)
        data = b""
        while True:
            chunk = s.recv(1 << 16)
            if not chunk:
                break
            data += chunk
    finally:
        s.close()
    return data


def _split(raw: bytes) -> tuple[int, bytes]:
    sep = raw.find(b"\r\n\r\n")
    if sep < 0:
        return 0, raw
    head, body = raw[:sep], raw[sep + 4:]
    words = head.split(b"\r\n")[0].split(b" ")
    status = int(words[1]) if len(words) > 1 and words[1].isdigit() else 0
    return status, body


def post_chat(body: bytes, api_key: str) -> tuple[int, bytes]:
    head = (f"POST /v1/chat/completions HTTP/1.1\r\n"
            f"Host: {HOST}:{PORT}\r\n"
            f"Accept: */*\r\n"
            f"Authorization: Bearer {api_key}\r\n"
            f"Content-Type: application/json\r\n"
            f"Content-Length: {len(body)}\r\n"
            f"Connection: close\r\n\r\n").encode("utf-8")
    return _split(_exchange(head + body, timeout=900))


def wait_ready(proc: subprocess.Popen, api_key: str, timeout_s: float = 300) -> None:
    """Poll /health until it answers 200 with the model loaded and no load running: READY and the
    engine's STATS have then passed, so request 000's stdin segment starts with its GENT line."""
    deadline = time.monotonic() + timeout_s
    head = (f"GET /health HTTP/1.1\r\nHost: {HOST}:{PORT}\r\n"
            f"Authorization: Bearer {api_key}\r\nConnection: close\r\n\r\n").encode("utf-8")
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            raise SystemExit(f"the server exited with {proc.returncode} before it was ready; see server.log")
        try:
            status, body = _split(_exchange(head, timeout=5))
        except OSError:
            status, body = 0, b""
        if status == 200:
            try:
                info = json.loads(body)
            except ValueError:
                info = {}
            if info.get("loaded") and not info.get("loading"):
                return
        time.sleep(0.25)
    raise SystemExit(f"the server did not become ready within {timeout_s:g} s; see server.log")


def stop(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    proc.terminate()                                   # SIGTERM: the server QUITs the engine, then exits
    try:
        proc.wait(timeout=20)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=10)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--out", default=str(REPO / "scratch" / "e4" / "rec"))
    ap.add_argument("--limit", type=int, default=0, help="record only the first N requests (0: all)")
    ap.add_argument("--engine-bin", default=str(FAKE),
                    help="engine binary the server starts (default: the fake engine; for E4-tee: tools/engine_tee.py)")
    ap.add_argument("--serve-only", action="store_true",
                    help="start the server, wait until ready, then keep it running until "
                         "SIGTERM/SIGINT instead of recording requests (default: record)")
    a = ap.parse_args()
    out = Path(a.out)
    out.mkdir(parents=True, exist_ok=True)

    api_key = open(KEYFILE, encoding="utf-8-sig").readline().strip()   # never printed
    if not api_key:
        raise SystemExit(f"{KEYFILE}: no key")
    requests = build_requests()
    if a.limit:
        requests = requests[:a.limit]
    replies = load_replies()

    stdin_log = out / "stdin.log"
    server_log = open(out / "server.log", "wb")
    # HOME points inside the workspace: the server's cache root (engine.log) follows Path.home(), and the
    # production model's cache dir under ~/.cache/basalt is shared with the running 8094 server.
    home = REPO / "scratch" / "e4" / "home"
    home.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ,
               HOME=str(home),
               PYTHONDONTWRITEBYTECODE="1",
               FAKE_ENGINE_LOG=str(stdin_log),
               FAKE_ENGINE_REPLIES=str(REPLIES))
    stdin_log.write_bytes(b"")                         # the recorder's own log starts fresh
    server_cmd = list(SERVER_CMD)
    server_cmd[server_cmd.index("--engine-bin") + 1] = a.engine_bin
    proc = subprocess.Popen(server_cmd, cwd=BASALT, env=env, stdout=server_log, stderr=subprocess.STDOUT)
    recorded = 0
    try:
        wait_ready(proc, api_key)
        if a.serve_only:
            def _term(signum, _frame):
                stop(proc)                            # the server QUITs the engine, then exits
                sys.exit(0)
            signal.signal(signal.SIGTERM, _term)
            signal.signal(signal.SIGINT, _term)
            print(f"serve-only: server ready on {HOST}:{PORT}; SIGTERM/SIGINT stops it", flush=True)
            rc = proc.wait()
            print(f"serve-only: server exited with {rc}", flush=True)
            server_log.close()
            return rc
        for k, (name, body) in enumerate(requests):
            with open(stdin_log, "rb") as f:
                before = f.seek(0, os.SEEK_END)
            status, sse = post_chat(body, api_key)
            # the fake engine appends and flushes before its first T line, so the request's whole
            # GENT frame is in the log by the time the answer is complete
            with open(stdin_log, "rb") as f:
                f.seek(before)
                segment = f.read()
            reply = replies[k % len(replies)]
            (out / f"{k:03d}.req.json").write_bytes(body)
            (out / f"{k:03d}.stdin").write_bytes(segment)
            (out / f"{k:03d}.reply.json").write_bytes(
                json.dumps({"reply": k % len(replies), "n_ids": len(reply), "ids": reply}).encode("utf-8"))
            (out / f"{k:03d}.sse").write_bytes(sse)
            recorded += 1
            flag = "" if status == 200 and sse.rstrip().endswith(b"data: [DONE]") else "  <-- CHECK"
            print(f"{k:03d} {name}: status={status} sse={len(sse)}B stdin={len(segment)}B "
                  f"reply={k % len(replies)} ({len(reply)} ids){flag}", flush=True)
    finally:
        stop(proc)
        server_log.close()
    print(f"recorded {recorded} requests under {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
