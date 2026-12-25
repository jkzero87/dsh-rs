#!/usr/bin/env python3
"""One short check of --think-stop on the real engine. It needs the GPU, so run it through gpu_check.sh:

    tools/gpu_check.sh --max-minutes 10 think-stop -- python3 tools/think_check.py

It starts engine-server with basalt-e5 on 127.0.0.1:8296, sends two greedy requests at effort low and stops it:
  call   write a long file with a tool call: a slice ends inside the call or the thought, and the call must
         come whole (finish tool_calls, arguments that parse, the last function there);
  think  a puzzle with a long thought: it must end with an answer.
For each it prints the passes (the engine's own "e5: length|stop" lines): tokens, read ms, tok/s. It ends with
THINK OK when both replies are good, the engine says more_grammar=1 and some reply took more than one pass; else
THINK FAILS and why. ENGINE (a command line) replaces the engine, for a dry run without a model.
"""
import json
import os
import re
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PORT = 8296
PASS = re.compile(r"e5: (length|stop) prompt \d+ = \d+ reused \+ (\d+) read in ([\d.]+) ms, (\d+) tokens in "
                  r"[\d.]+ ms \(([\d.]+) tok/s\)")
WRITE = {"type": "function", "function": {
    "name": "write", "description": "Write a file.",
    "parameters": {"type": "object", "required": ["file_path", "content"], "properties": {
        "file_path": {"type": "string"}, "content": {"type": "string"}}}}}
ASKS = {
    "call": ("Write /tmp/shapes.py with one call of the write tool: 40 Python functions, area_1 to area_40, each with a "
             "docstring of two lines and a different formula. Do not shorten it.", [WRITE]),
    "think": ("Find every way to place 5 queens and 3 knights on a 6x6 board so that no piece attacks another, or prove "
              "that there is none. Check your answer twice, then give it in one line.", None),
}


def ask(key, text, tools):
    body = {"model": "check", "stream": True, "temperature": 0, "max_tokens": 32768, "reasoning_effort": "low",
            "messages": [{"role": "user", "content": text}]}
    if tools:
        body["tools"] = tools
    body["stream_options"] = {"include_usage": True}
    req = urllib.request.Request(f"http://127.0.0.1:{PORT}/v1/chat/completions", json.dumps(body).encode(),
                                 {"Content-Type": "application/json", "Authorization": "Bearer " + key})
    got = {"thought": "", "text": "", "args": "", "finish": None, "usage": None}
    with urllib.request.urlopen(req, timeout=300) as reply:
        for line in reply:
            if not line.startswith(b"data: {"):
                continue
            chunk = json.loads(line[6:])
            got["usage"] = chunk.get("usage") or got["usage"]
            for choice in chunk.get("choices") or []:
                delta = choice.get("delta") or {}
                got["thought"] += delta.get("reasoning_content") or ""
                got["text"] += delta.get("content") or ""
                for call in delta.get("tool_calls") or []:
                    got["args"] += call["function"].get("arguments") or ""
                got["finish"] = choice.get("finish_reason") or got["finish"]
    return got


def main():
    model = next((line.split("=", 1)[1].strip().strip('"') for line in open(os.path.expanduser("~/bin/manifiestate_qwen4"))
                  if line.startswith("MODEL=")), "")
    engine = shlex.split(os.environ["ENGINE"]) if "ENGINE" in os.environ else [
        f"{REPO}/scratch/e5/basalt-011-src/bin/basalt-e5", "--serve", "--model", os.path.expandvars(model),
        "--max-context", "131072", "--kv", "int8", "--drafter", "dflash2", "--max-running", "1", "--gpu", "0",
        "--grammar", "on", "--prompt-cache", "0", "--vision"]
    out = os.environ.get("GPU_CHECK_DIR") or tempfile.mkdtemp(prefix="think_check_")
    key, log = "check", os.path.join(out, "server.log")
    with open(os.path.join(out, "key"), "w") as f:
        f.write(key + "\n")
    env = dict(os.environ, E5_MODE="serve", DSH_TOKENIZER_DIR=f"{REPO}/scratch/e2/tok")
    wrong, sliced = [], False
    with open(log, "w") as to:
        server = subprocess.Popen(
            [f"{REPO}/target/release/engine-server", "--listen", f"127.0.0.1:{PORT}", "--api-key-file",
             os.path.join(out, "key"), "--model-name", "check", "--think-stop", "on", "--", *engine],
            stdin=subprocess.DEVNULL, stdout=to, stderr=to, env=env, start_new_session=True)
    try:
        for _ in range(300):
            try:
                urllib.request.urlopen(urllib.request.Request(
                    f"http://127.0.0.1:{PORT}/v1/models", headers={"Authorization": "Bearer " + key}), timeout=2)
                break
            except OSError:
                if server.poll() is not None:
                    break
                time.sleep(1)
        else:
            sys.exit(f"THINK FAILS: the server never came up, see {log}")
        if server.poll() is not None:
            sys.exit(f"THINK FAILS: the server ended with {server.returncode}, see {log}")
        if "engine-server: think-stop on" not in open(log, errors="replace").read():
            wrong.append("the engine does not say more_grammar=1: build basalt-e5 again")
        for name, (text, tools) in ASKS.items():
            before = len(open(log, errors="replace").read())
            t0 = time.time()
            got = ask(key, text, tools)
            took = time.time() - t0
            time.sleep(0.5)  # the engine's last line goes through the server's log
            new = open(log, errors="replace").read()[before:]
            passes = PASS.findall(new)
            sliced |= len(passes) > 1
            print(f"{name}: {took:.1f} s, finish {got['finish']}, thought {len(got['thought'])} characters, text "
                  f"{len(got['text'])}, arguments {len(got['args'])}, usage {json.dumps(got['usage'])}")
            for end, read, ms, tokens, speed in passes:
                print(f"    {end:6} {tokens:>6} tokens at {speed} tok/s, read {read} in {ms} ms")
            for line in re.findall(r"engine-server: (?:think-stop closed|thinking budget|the model ended).*", new):
                print("    " + line)
            if name == "call":
                try:
                    content = json.loads(got["args"])["content"]
                except (ValueError, KeyError, TypeError):
                    content = ""
                if got["finish"] != "tool_calls" or "area_40" not in content:
                    wrong.append("the tool call did not come whole")
            elif got["finish"] != "stop" or not got["text"].strip():
                wrong.append("the long thought has no answer")
        if not sliced:
            wrong.append("no reply took more than one pass: nothing was checked")
    finally:
        os.killpg(server.pid, signal.SIGTERM)
        try:
            server.wait(20)
        except subprocess.TimeoutExpired:
            os.killpg(server.pid, signal.SIGKILL)
    print("THINK FAILS: " + "; ".join(wrong) if wrong else "THINK OK")
    print("log: " + log)
    sys.exit(bool(wrong))


if __name__ == "__main__":
    main()
