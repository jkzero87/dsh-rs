#!/usr/bin/env python3
"""E4c-3: the Rust engine-server and Basalt's Python server, both on the REAL engine. Same client,
same requests, a fresh server for every pass. Run it under tools/gpu_check.sh.

  e4c3.py capture                 (production up) save the engine child's argv, cwd, env differences
  e4c3.py smoke OUT               B2: engine-server, one small streamed request
  e4c3.py pass rust|python OUT    B3/B4: the 20 requests of scratch/e4/e4c3-set.json, in order
  e4c3.py cancel OUT REF          B5 + B6: cancels and PMATCH, engine lines timestamped; REF = a rust pass
  e4c3.py serve-rust -- CMD...    B7: engine-server up while CMD runs
  e4c3.py compare A B             normalized SSE bodies of two passes (no GPU)
  e4c3.py stats DIR...            time to first token, decode speed, total (no GPU)
  e4c3.py commands OUT            (no GPU) both servers on a stub engine: the bytes each one sends
  e4c3.py ts-tee LOG -- CMD...    internal: pass-through that logs protocol lines with timestamps

Every request: temperature 0 (greedy), max_completion_tokens 256; the rest as recorded.
The API key is read from its file and never printed.
"""
import http.client, json, os, re, signal, statistics, subprocess, sys, threading, time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
E4 = os.path.join(REPO, "scratch/e4")
ENGINE = os.path.join(E4, "e4c3-engine.json")
SET = os.path.join(E4, "e4c3-set.json")
KEYFILE = os.path.expanduser("~/.config/llama/api_key")
BASALT = os.path.expanduser("~/engines/basalt-0.9.0")
MODEL = os.path.expanduser("~/engines/basalt-qwen4/models/Qwen4-35B-A3B-NVFP4.basalt")
RUST_PORT, PY_PORT, CAP = 8297, 8295, 256
# production's flags (~/bin/manifiestate_qwen4), only host, port differ
PY_FLAGS = ["--alias", "qwen4-35b-a3b-nvfp4", "--max-context", "131072", "--kv", "int8",
            "--reasoning-effort", "medium", "--reasoning-budget-tokens", "16384", "--answer-room", "0",
            "--drafter", "dflash2", "--fit-max-tokens", "--vision", "dynamic", "--max-running", "1"]


def log(*a):
    print(time.strftime("[%H:%M:%S]"), *a, flush=True)


# ---- servers -------------------------------------------------------------------------------------
def vram():
    return int(subprocess.check_output(["nvidia-smi", "--query-gpu=memory.used",
                                        "--format=csv,noheader,nounits"]).split()[0])


def compute_holders():
    """The type-C processes of GPU 0 as "PID NAME" strings (the rule of tools/gpu_compute.sh): only type C
    counts, the desktop processes are type G or C+G and do not count. As vram(), an error propagates."""
    out = subprocess.check_output(["nvidia-smi", "-i", "0", "-q", "-d", "PIDS"], text=True)
    pid = type_ = ""
    holders = []
    for line in out.splitlines():
        v = re.sub(r"^[^:]*: *", "", line)
        if re.match(r"^ *Process ID +:", line):
            pid = v
        elif re.match(r"^ *Type +:", line):
            type_ = v
        elif re.match(r"^ *Name +:", line):
            if type_ == "C":
                w = v.split()
                holders.append(f"{pid} {w[0] if w else ''}")
    return holders


class Server:
    def __init__(self, side, out, tee=None):
        os.makedirs(out, exist_ok=True)
        self.log = os.path.join(out, "server.log")
        self.port = RUST_PORT if side == "rust" else PY_PORT
        env, cwd = dict(os.environ), BASALT
        if side == "rust":
            e = json.load(open(ENGINE))
            env.update(e["env"])
            env["DSH_TOKENIZER_DIR"] = os.path.join(E4, "../e2/tok")
            cwd, engine = e["cwd"], e["argv"]
            if tee:
                engine = [sys.executable, os.path.abspath(__file__), "ts-tee", tee, "--"] + engine
            cmd = [os.path.join(REPO, "target/release/engine-server"), "--listen", f"127.0.0.1:{self.port}",
                   "--api-key-file", KEYFILE, "--model-name", "qwen4-35b-a3b-nvfp4", "--"] + engine
            ready = "engine-server: listening on"
        else:
            cmd = [f"{BASALT}/bin/basalt", "serve", MODEL, *PY_FLAGS, "--host", "127.0.0.1",
                   "--port", str(self.port), "--api-key-file", KEYFILE]
            ready = "[server] weights  loaded"
        t = time.time()
        self.p = subprocess.Popen(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                                  stdout=open(self.log, "wb"), stderr=subprocess.STDOUT)
        while ready not in open(self.log, errors="replace").read():
            if self.p.poll() is not None or time.time() - t > 180:
                tail = open(self.log, errors="replace").read()[-1500:]
                self.stop()
                sys.exit(f"{side} server did not start:\n{tail}")
            time.sleep(0.3)
        log(f"{side} server ready in {time.time() - t:.1f}s, VRAM {vram()} MiB")

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.stop()

    def stop(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(20)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait()
        holders = []
        for _ in range(120):           # the engine child ends on its stdin's EOF
            holders = compute_holders()
            if not holders:
                return
            time.sleep(0.5)
        sys.exit(f"the GPU was not released: still held by {', '.join(holders)}")


# ---- client --------------------------------------------------------------------------------------
def load(d):
    r = json.load(open(os.path.join(E4, "http", d, "req.json")))
    r["temperature"] = 0
    r.pop("max_tokens", None)
    r["max_completion_tokens"] = CAP
    return r


def is_token(chunk):
    for c in chunk.get("choices") or []:
        d = c.get("delta") or {}
        if any(d.get(k) for k in ("content", "reasoning_content", "reasoning", "tool_calls")):
            return True
    return False


def chat(port, req, stop_after=None, close_after_s=None):
    """One streamed request. stop_after: close after N token chunks. close_after_s: close that long
    after sending, whatever came. Returns (raw body, facts)."""
    key = open(KEYFILE).readline().strip()
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=600)
    body, t0 = json.dumps(req).encode(), time.time()
    conn.request("POST", "/v1/chat/completions", body,
                 {"Content-Type": "application/json", "Authorization": "Bearer " + key})
    sock = conn.sock
    if close_after_s is not None:
        time.sleep(close_after_s)
        sock.shutdown(2), sock.close(), conn.close()
        return b"", {"closed_at": time.time()}
    resp = conn.getresponse()
    raw, first, last, n, usage, timings = [], None, None, 0, None, {}
    for line in resp:
        raw.append(line)
        if not line.startswith(b"data: {"):
            continue
        j = json.loads(line[6:])
        if is_token(j):
            last, n = time.time(), n + 1
            first = first or last
            if stop_after and n >= stop_after:
                sock.shutdown(2), resp.close(), conn.close()
                return b"".join(raw), {"closed_at": time.time(), "chunks": n}
        usage, timings = j.get("usage") or usage, j.get("timings") or timings
    end = time.time()
    conn.close()
    f = {"status": resp.status, "ttft_s": first and first - t0, "total_s": end - t0, "chunks": n,
         "prompt": (usage or {}).get("prompt_tokens"), "out": (usage or {}).get("completion_tokens"),
         "timings": timings, "done": raw[-2:-1] == [b"data: [DONE]\n"]}
    if f["out"] and f["out"] > 1 and last > first:
        f["client_tps"] = (f["out"] - 1) / (last - first)
    return b"".join(raw), f


def show(d, f):
    log(f"{d[-4:]} prompt={f['prompt']} cached={f['timings'].get('cache_n')} out={f['out']} "
        f"ttft={f['ttft_s'] or 0:.2f}s total={f['total_s']:.2f}s decode={f['timings'].get('predicted_per_second')} "
        f"status={f['status']} done={f['done']}")


def run_pass(side, out):
    facts = {}
    with Server(side, out) as s:
        t = time.time()
        for d in json.load(open(SET))["requests"]:
            raw, f = chat(s.port, load(d))
            open(os.path.join(out, d + ".sse"), "wb").write(raw)
            facts[d] = f
            show(d, f)
        log(f"{side} pass: {time.time() - t:.1f}s for {len(facts)} requests")
    json.dump(facts, open(os.path.join(out, "facts.json"), "w"), indent=1)


# ---- comparison ------------------------------------------------------------------------------------
CLOCK = ("prompt_ms", "prompt_per_token_ms", "prompt_per_second", "predicted_ms", "predicted_per_token_ms",
         "predicted_per_second", "read_ms", "read_per_second")


def normalize(raw):
    """recorded_sse_real.rs: comment events dropped; chatcmpl id, created and tool call ids replaced.
    One addition, needed for two live runs: the timings fields that are clock readings."""
    out, lines, i = [], raw.splitlines(keepends=True), 0
    while i < len(lines):
        l = lines[i]
        i += 1
        if l.startswith(b":"):
            i += i < len(lines) and lines[i] == b"\n"
            continue
        if l.startswith(b"data: {"):
            j, s = json.loads(l[6:]), l.decode()
            if str(j.get("id", "")).startswith("chatcmpl-"):
                s = s.replace(j["id"], "<CID>")
            s = re.sub(r'"created": \d+', '"created": <T>', s, count=1)
            for c in j.get("choices") or []:
                for t in (c.get("delta") or {}).get("tool_calls") or []:
                    if str(t.get("id", "")).startswith("call_"):
                        s = s.replace(t["id"], "<TCID>")
            if j.get("timings"):
                for k in CLOCK:
                    s = re.sub(rf'"{k}": [^,}}]+', f'"{k}": <T>', s)
            l = s.encode()
        out.append(l)
    return b"".join(out)


def message(raw):
    """The reply itself, whatever the chunk borders: reasoning, content, tool calls, finish."""
    r = {"reasoning": "", "content": "", "tools": {}, "finish": None}
    for l in raw.splitlines():
        if not l.startswith(b"data: {"):
            continue
        for c in json.loads(l[6:]).get("choices") or []:
            d = c.get("delta") or {}
            r["reasoning"] += d.get("reasoning_content") or d.get("reasoning") or ""
            r["content"] += d.get("content") or ""
            for t in d.get("tool_calls") or []:
                f, slot = t.get("function") or {}, r["tools"].setdefault(t["index"], ["", ""])
                slot[0] += f.get("name") or ""
                slot[1] += f.get("arguments") or ""
            r["finish"] = c.get("finish_reason") or r["finish"]
    return r


def first_diff(a, b):
    i = next((k for k, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
    return i, a[max(0, i - 60):i + 60], b[max(0, i - 60):i + 60]


def compare(a, b):
    same = msg = 0
    reqs = json.load(open(SET))["requests"]
    for d in reqs:
        x, y = (open(os.path.join(p, d + ".sse"), "rb").read() for p in (a, b))
        nx, ny, m = normalize(x), normalize(y), message(x) == message(y)
        same += nx == ny
        msg += m
        if nx != ny:
            i, p, q = first_diff(nx, ny)
            print(f"DIFF {d} message_equal={m} at byte {i}\n  A {p!r}\n  B {q!r}")
    print(f"{a} vs {b}: SSE identical {same}/{len(reqs)}, message identical {msg}/{len(reqs)}")


def stats(dirs):
    print("| run | ttft med | ttft max | decode med (engine) | decode max | decode med (client) | total med | total max | sum |")
    print("|---|---|---|---|---|---|---|---|---|")

    def row(name, fs):
        tt, tot = [f["ttft_s"] for f in fs if f["ttft_s"]], [f["total_s"] for f in fs]
        long = [f for f in fs if (f["out"] or 0) >= 32]     # a 6-token reply says nothing about speed
        eng, cli = [f["timings"]["predicted_per_second"] for f in long], [f["client_tps"] for f in long]
        m = statistics.median
        print(f"| {name} | {m(tt):.2f} | {max(tt):.2f} | {m(eng):.1f} | {max(eng):.1f} | {m(cli):.1f} | "
              f"{m(tot):.2f} | {max(tot):.2f} | {sum(tot):.1f} |")
    every = []
    for p in dirs:
        fs = list(json.load(open(os.path.join(p, "facts.json"))).values())
        every += fs
        row(os.path.basename(p.rstrip("/")), fs)
    row("all", every)


# ---- B5, B6 ------------------------------------------------------------------------------------------
def tee_lines(path):
    return [(float(t), w, l) for t, w, l in (x.rstrip("\n").split("\t", 2) for x in open(path))]


def wait_line(path, pred, since, limit=120):
    end = time.time() + limit
    while time.time() < end:
        for t, w, l in tee_lines(path):
            if t >= since and pred(w, l):
                return t, l
        time.sleep(0.05)
    return None, None


def cancel(out, ref):
    os.makedirs(out, exist_ok=True)
    tee, sel = os.path.abspath(os.path.join(out, "engine-lines.tsv")), json.load(open(SET))
    open(tee, "w").close()
    # b first, on the fresh engine: nothing is cached. The requests after a cancel are the two whose replies
    # were byte-identical in every pass (the longer ones differ between Basalt's own runs).
    a, a_next, b_next = sel["requests"][4], sel["requests"][2], sel["requests"][1]
    res = {}

    def check(name, d):
        raw, f = chat(RUST_PORT, load(d))
        open(os.path.join(out, name + ".sse"), "wb").write(raw)
        x, y = message(raw), message(open(os.path.join(ref, d + ".sse"), "rb").read())
        res[name] = {"message_equal_to_ref": x == y, "status": f["status"], "done": f["done"], "ttft_s": f["ttft_s"],
                     "cached": f["timings"].get("cache_n"), "prompt": f["prompt"], "out": f["out"]}
        log(name, res[name])
        if x != y:
            log("  first difference", first_diff(json.dumps(y), json.dumps(x)))

    with Server("rust", out, tee=tee) as _:
        t = time.time()
        _, f = chat(RUST_PORT, load(sel["cancel_prefill"]), close_after_s=1.5)
        th = threading.Thread(target=lambda: check("b_next", b_next))
        th.start()
        td, l = wait_line(tee, lambda w, l: w == "O" and l.startswith("BDONE"), t)
        since = [x for x in tee_lines(tee) if x[0] >= t]
        get = lambda w, p: next((x for x in since if x[1] == w and x[2].startswith(p)), (None, None, None))
        th.join()
        res["b_cancel"] = {"bgen_to_close_s": f["closed_at"] - (get("I", "BGEN")[0] or t),
                           "close_to_bstop_s": (get("I", "BSTOP")[0] or 0) - f["closed_at"],
                           "close_to_bdone_s": td and td - f["closed_at"], "bdone": l,
                           "resume": get("O", "RESUME")[2], "done": get("O", "DONE")[2],
                           "prompt": get("O", "PROMPT")[2]}
        log("b_cancel", res["b_cancel"])

        t = time.time()
        _, f = chat(RUST_PORT, load(a), stop_after=5)
        td, l = wait_line(tee, lambda w, l: w == "O" and l.startswith("BDONE"), t)
        res["a_cancel"] = {"close_to_bdone_s": td and td - f["closed_at"], "bdone": l}
        log("a_cancel", res["a_cancel"])
        check("a_next", a_next)
        check("a_same_again", a)
    pm = [(w, l) for _, w, l in tee_lines(tee) if l.startswith("PMATCH")]
    res["pmatch"] = pm
    log("PMATCH traffic", pm)
    json.dump(res, open(os.path.join(out, "result.json"), "w"), indent=1)


def ts_tee(path, cmd):
    """Copy stdin/stdout unchanged; log protocol lines as time<TAB>I|O<TAB>line (bodies skipped)."""
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    f, lock = open(path, "a", buffering=1), threading.Lock()

    def note(w, l):
        with lock:
            f.write(f"{time.time():.4f}\t{w}\t{l.decode(errors='replace').rstrip()[:200]}\n")

    def pump_in():
        src = sys.stdin.buffer
        try:
            while l := src.readline():
                body = src.read(int(l.split()[1])) if l.startswith(b"PROMPT ") else b""
                note("I", l)
                p.stdin.write(l + body)
                p.stdin.flush()
            p.stdin.close()
        except OSError:
            pass
    threading.Thread(target=pump_in, daemon=True).start()
    for l in p.stdout:
        note("O", l)
        sys.stdout.buffer.write(l)
        sys.stdout.buffer.flush()
    sys.exit(p.wait())


# ---- the commands each server sends, on a stub engine (no GPU) ---------------------------------------
def stub(argv):
    """The slot protocol with a fixed 3-token reply. Every stdin byte goes to E4C3_STUB_LOG."""
    if "--serve" not in argv:                         # --list-flags, --gpu-plan: the real binary answers
        os.execv(f"{BASALT}/bin/basalt", [f"{BASALT}/bin/basalt", *argv])
    live = os.path.join(E4, "oracle-2/live")
    for l in open(os.path.join(live, os.listdir(live)[0], "stdout.log"), errors="replace"):
        print(l, end="", flush=True)
        if l.startswith("READY"):
            break
    f, h, n, src = open(os.environ["E4C3_STUB_LOG"], "ab", buffering=0), 0, {}, sys.stdin.buffer
    while l := src.readline():
        w = l.split()
        body = src.read(int(w[1])) if w[:1] == [b"PROMPT"] else b""
        f.write(l + body)
        if w[0] == b"PROMPT":
            h += 1
            n[h] = 100 + h
            print("PROMPT", h, n[h], flush=True)
        elif w[0] == b"PMATCH":
            print("PMATCH", int(w[1]), f"0:{n[h - 1] + 2 if h > 1 else 0}", flush=True)
        elif w[0] == b"BGEN":
            left = w[2].decode()
            print(f"RESUME 0 {n[h]} {left}\nREUSED 0\nDONE 0 {n[h]} 10.0 0.0 length 0 0 0 0 0 0 0 0 0 0 0 0\n"
                  "BADM 0 2\nBT 0 1000 1001\nBT 0 1002\nBDONE 0 3 stop 5.0 1 2 2 0 0 0 0", flush=True)
        elif w[0] == b"QUIT":
            return


def commands(out):
    import shutil
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    wrap = os.path.join(out, "stub-engine")
    open(wrap, "w").write(f'#!/bin/sh\nexec {sys.executable} {os.path.abspath(__file__)} stub "$@"\n')
    os.chmod(wrap, 0o755)
    logs = {}
    for side, port in (("rust", RUST_PORT), ("python", PY_PORT)):
        logs[side] = os.path.join(out, side + ".stdin")
        env = dict(os.environ, E4C3_STUB_LOG=logs[side], DSH_TOKENIZER_DIR=os.path.join(E4, "../e2/tok"))
        cmd = [os.path.join(REPO, "target/release/engine-server"), "--listen", f"127.0.0.1:{port}", "--api-key-file",
               KEYFILE, "--model-name", "qwen4-35b-a3b-nvfp4", "--", wrap, "--serve"] if side == "rust" else \
              [f"{BASALT}/.venv/bin/python", "-m", "serve.server", "--engine-bin", wrap, "--model", MODEL, *PY_FLAGS,
               "--host", "127.0.0.1", "--port", str(port), "--api-key-file", KEYFILE]
        slog = os.path.join(out, side + ".log")
        p = subprocess.Popen(cmd, cwd=BASALT, env=env, stdin=subprocess.DEVNULL, stdout=open(slog, "wb"),
                             stderr=subprocess.STDOUT)
        try:
            end = time.time() + 40
            while not re.search("listening on|weights  loaded", open(slog, errors="replace").read()):
                if p.poll() is not None or time.time() > end:
                    sys.exit(f"{side} did not start: " + open(slog, errors="replace").read()[-1500:])
                time.sleep(0.2)
            for d in json.load(open(SET))["requests"]:
                _, f = chat(port, load(d))
                if f["status"] != 200 or not f["done"]:
                    sys.exit(f"{side} {d}: {f}")
        finally:
            p.terminate()
            p.wait(20)

    def split(path):
        """[(command name, full bytes)], one list per request; what comes before the first PROMPT is dropped."""
        b, reqs = open(path, "rb"), []
        while l := b.readline():
            w = l.split()
            if w[0] == b"PROMPT":
                reqs.append([(b"PROMPT", l + b.read(int(w[1])))])
            elif reqs and w[0] not in (b"QUIT", b"STATS"):
                reqs[-1].append((w[0], l))
        return reqs
    r, y = split(logs["rust"]), split(logs["python"])
    names = lambda q: [n.decode() for n, _ in q]
    for i, (a, c) in enumerate(zip(r, y)):
        for kind in (b"PROMPT", b"BGEN"):
            u, v = ([x for n, x in q if n == kind] for q in (a, c))
            if u != v:
                print(f"request {i}: {kind.decode()} differs", first_diff(u[0], v[0]) if u and v else (len(u), len(v)))
    same = sum([x for x in a if x[0] in (b"PROMPT", b"BGEN")] == [x for x in c if x[0] in (b"PROMPT", b"BGEN")]
               for a, c in zip(r, y))
    print(f"requests rust={len(r)} python={len(y)}; PROMPT and BGEN bytes identical: {same}")
    for side, q in (("rust", r), ("python", y)):
        print(side, "command order:", {" ".join(names(x)): sum(names(x) == names(z) for z in q) for x in q})
    if r and y:
        print("a BGEN:", next(x for n, x in y[0] if n == b"BGEN")[:200])


# ---- B1 ----------------------------------------------------------------------------------------------
def capture():
    def env_of(pid):
        raw = open(f"/proc/{pid}/environ", "rb").read().decode(errors="replace")
        return dict(x.split("=", 1) for x in raw.split("\0") if "=" in x)
    pid = subprocess.check_output(["pgrep", "-f", f"^{BASALT}/bin/basalt --serve"]).split()[0].decode()
    argv = open(f"/proc/{pid}/cmdline").read().rstrip("\0").split("\0")
    ppid = re.search(r"PPid:\s+(\d+)", open(f"/proc/{pid}/status").read()).group(1)
    server = open(f"/proc/{ppid}/cmdline").read().rstrip("\0").split("\0")
    cwd, e = os.readlink(f"/proc/{pid}/cwd"), env_of(pid)
    secret = re.compile("KEY|TOKEN|SECRET|PASS|CRED|AUTH", re.I)
    diff = {k: v for k, v in e.items() if os.environ.get(k) != v}
    keep = {k: v for k, v in diff.items() if re.match("BASALT|CUDA|NVIDIA|LD_|OMP|MALLOC|GOMP", k) and not secret.search(k)}
    json.dump({"argv": argv, "cwd": cwd, "env": keep, "server_argv": server}, open(ENGINE, "w"), indent=1)
    print("engine argv:", " ".join(argv), "\ncwd:", cwd, "\nenv kept:", keep)
    print("other env names that differ from this shell:", sorted(set(diff) - set(keep)))
    print("server argv:", " ".join(server))


def main():
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))    # `with Server` still stops the server
    a = sys.argv[1:] or ["help"]
    if a[0] == "capture":
        capture()
    elif a[0] == "smoke":
        with Server("rust", a[1]) as s:
            for d in json.load(open(SET))["requests"][:1]:
                raw, f = chat(s.port, load(d))
                show(d, f)
                print(raw.decode())
    elif a[0] == "pass":
        run_pass(a[1], a[2])
    elif a[0] == "cancel":
        cancel(a[1], a[2])
    elif a[0] == "serve-rust":
        with Server("rust", os.environ.get("GPU_CHECK_DIR", E4 + "/b7")):
            sys.exit(subprocess.call(a[a.index("--") + 1:]))
    elif a[0] == "compare":
        compare(a[1], a[2])
    elif a[0] == "stats":
        stats(a[1:])
    elif a[0] == "stub":
        stub(a[1:])
    elif a[0] == "commands":
        commands(os.path.abspath(a[1]))
    elif a[0] == "ts-tee":
        ts_tee(a[1], a[3:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
