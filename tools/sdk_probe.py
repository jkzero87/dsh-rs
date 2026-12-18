#!/usr/bin/env python3
"""Piece 5, step 1: drive one real prompt through dsh's SDK protocol and record every frame.

This is the oracle recorder for piece 5. It speaks the protocol documented in
deepseek-harness packages/sdk/protocol/README.md (newline-delimited JSON-RPC 2.0
over the runtime's stdin/stdout) to `dsh --profile sdk`, and writes every frame,
in both directions, with a millisecond timestamp, so the Rust driver can be
checked against the same sequence.

Sequence: initialize -> session/prompt -> session/wait -> shutdown.
Server requests are answered conservatively: approval/request -> rejected,
user-question/ask -> cancelled (the probe prompt needs no tools).

The runtime is the pinned worktree manos uses (same dsh as the desktop app).
DSH_HOME is a private directory (default: scratch/sdk-home), so sessions are
written there and nothing in the desktop profile changes. The Basalt API key is
read from ~/.config/llama/api_key into the child's environment; it is never
written to disk or printed.

Usage:
  sdk_probe.py [--prompt TEXT] [--effort low|high|xhigh] [--out FILE] [--home DIR] [--timeout S]
"""
import argparse
import json
import os
import subprocess
import sys
import threading
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
WORKTREE = Path.home() / "deepseek-harness-worktrees" / "manos-runtime"
NODE = Path.home() / ".local" / "node-current" / "bin" / "node"
TSX = WORKTREE / "node_modules" / "tsx" / "dist" / "esm" / "index.mjs"
BIN = WORKTREE / "apps" / "cli" / "src" / "bin.ts"
TSCONFIG = WORKTREE / "tsconfig.json"
KEY_FILE = Path.home() / ".config" / "llama" / "api_key"
PROVIDER = "basalt-local"
MODEL = "qwen4-35b-a3b-nvfp4"

# Provider rows copied from local-llm-lab manos/dsh-basalt.overlay.yml (no secret: the key comes from the env).
PATCH = """\
- id: llm-pi-ai
  config:
    providers:
      basalt-local:
        displayName: basalt-local
        apiKeyEnv: LLAMACPP_LOCAL_API_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:8094/v1
        streamIdleTimeoutMs: 900000
        compat:
          supportsReasoningEffort: true
        models:
          - id: qwen4-35b-a3b-nvfp4
            name: "Qwen4 35B-A3B NVFP4 · Basalt 92K"
            contextWindow: 94208
            maxTokens: 16384
            input: [ text, image ]
            reasoningEfforts:
              off: "off"
              low: low
              high: high
              xhigh: xhigh
- id: agent-default-model
  config:
    provider: basalt-local
    model: qwen4-35b-a3b-nvfp4
    reasoningEffort: high
"""


class Wire:
    def __init__(self, proc, out_path, t0):
        self.proc, self.t0 = proc, t0
        self.out = open(out_path, "w", encoding="utf-8")
        self.lock = threading.Lock()
        self.next_id = 1
        self.pending = {}
        self.idle = threading.Event()

    def stamp(self):
        return round((time.monotonic() - self.t0) * 1000, 3)

    def log(self, direction, frame):
        with self.lock:
            self.out.write(json.dumps({"t_ms": self.stamp(), "dir": direction, "frame": frame}, ensure_ascii=False) + "\n")
            self.out.flush()

    def send(self, frame):
        self.log("out", frame)
        self.proc.stdin.write((json.dumps(frame) + "\n").encode())
        self.proc.stdin.flush()

    def request(self, method, params=None, timeout=600):
        with self.lock:
            rid = self.next_id
            self.next_id += 1
            waiter = {"event": threading.Event(), "reply": None}
            self.pending[rid] = waiter
        frame = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            frame["params"] = params
        start = self.stamp()
        self.send(frame)
        if not waiter["event"].wait(timeout):
            raise TimeoutError(f"{method}: no response in {timeout} s")
        reply = waiter["reply"]
        if "error" in reply:
            raise RuntimeError(f"{method} failed: {json.dumps(reply['error'])[:500]}")
        return reply.get("result"), self.stamp() - start

    def answer(self, frame):
        method = frame["method"]
        if method == "approval/request":
            result = {"outcome": "rejected"}
        elif method == "user-question/ask":
            result = {"cancelled": True}
        else:
            self.send({"jsonrpc": "2.0", "id": frame["id"], "error": {"code": -32601, "message": f"probe does not handle {method}"}})
            return
        self.send({"jsonrpc": "2.0", "id": frame["id"], "result": result})

    def read_loop(self):
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", "replace").strip()
            if not line:
                continue
            try:
                frame = json.loads(line)
            except json.JSONDecodeError:
                self.log("in-unparsed", line[:2000])
                continue
            self.log("in", frame)
            if "id" in frame and "method" in frame:
                self.answer(frame)
            elif "id" in frame:
                waiter = self.pending.pop(frame["id"], None)
                if waiter:
                    waiter["reply"] = frame
                    waiter["event"].set()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--prompt", default="Reply with exactly one word: ok. Do not call any tool.")
    parser.add_argument("--effort", default="low", choices=["low", "high", "xhigh"])
    parser.add_argument("--out", default=str(REPO / "scratch" / "sdk-probe-frames.jsonl"))
    parser.add_argument("--home", default=str(REPO / "scratch" / "sdk-home"))
    parser.add_argument("--timeout", type=int, default=600)
    args = parser.parse_args()

    for path in (NODE, TSX, BIN, TSCONFIG, KEY_FILE):
        if not path.exists():
            print(f"missing: {path}", file=sys.stderr)
            return 2
    home = Path(args.home)
    home.mkdir(parents=True, exist_ok=True)
    patch = home / "probe-basalt.patch.yml"
    patch.write_text(PATCH, encoding="utf-8")
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)

    env = dict(os.environ)
    env.update({
        "DSH_HOME": str(home),
        "TSX_TSCONFIG_PATH": str(TSCONFIG),
        "LLAMACPP_LOCAL_API_KEY": KEY_FILE.read_text().strip(),
    })
    command = [str(NODE), "--import", TSX.as_uri(), str(BIN), "--profile", "sdk", "--patch", str(patch)]
    stderr_path = Path(args.out).with_suffix(".stderr.txt")
    t0 = time.monotonic()
    with open(stderr_path, "w", encoding="utf-8") as stderr_file:
        proc = subprocess.Popen(command, cwd=str(REPO), env=env, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=stderr_file)
        wire = Wire(proc, args.out, t0)
        reader = threading.Thread(target=wire.read_loop, daemon=True)
        reader.start()
        session_id = f"probe-{int(time.time())}"
        timings = {}
        try:
            result, timings["initialize_ms"] = wire.request("initialize", {
                "cwd": str(REPO), "provider": PROVIDER, "model": MODEL,
                "reasoningEffort": args.effort, "approvalRequests": True,
            }, timeout=60)
            print("initialize ->", json.dumps(result))
            result, timings["prompt_receipt_ms"] = wire.request("session/prompt", {
                "sessionId": session_id, "contentBlocks": [{"type": "text", "text": args.prompt}],
            })
            print("session/prompt ->", json.dumps(result))
            _, timings["wait_ms"] = wire.request("session/wait", {"sessionId": session_id}, timeout=args.timeout)
            _, timings["shutdown_ms"] = wire.request("shutdown", timeout=30)
        except Exception as error:  # report and still stop the runtime
            print("ERROR:", error)
            proc.kill()
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            proc.kill()
        reader.join(timeout=5)
        timings["total_ms"] = wire.stamp()

    counts = {}
    final_text = []
    for line in open(args.out, encoding="utf-8"):
        row = json.loads(line)
        frame = row["frame"]
        key = f"{row['dir']} {frame.get('method', 'response') if isinstance(frame, dict) else 'unparsed'}"
        counts[key] = counts.get(key, 0) + 1
        if isinstance(frame, dict) and frame.get("method") == "session.event":
            event = frame.get("params", {}).get("event", {})
            if event.get("type") == "assistant/message":
                final_text.append(json.dumps(event.get("data"), ensure_ascii=False)[:300])
    print("session id:", session_id)
    print("exit code:", proc.returncode)
    print("timings (ms):", json.dumps({k: round(v, 1) for k, v in timings.items()}))
    print("frames by direction and method:")
    for key, value in sorted(counts.items()):
        print(f"  {value:5d}  {key}")
    print("assistant/message events (first 300 chars each):")
    for text in final_text:
        print("  ", text)
    print("frames:", args.out)
    print("stderr:", stderr_path, f"({stderr_path.stat().st_size} bytes)")
    return 0 if proc.returncode == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
