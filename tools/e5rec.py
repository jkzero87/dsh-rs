#!/usr/bin/env python3
"""E5 recordings: drives Basalt's engine child directly (its line protocol) and saves what it did.
Run the GPU modes under tools/gpu_check.sh. The formats are in docs/e5-recordings.md.

  e5rec.py prompts                 (no GPU) write scratch/e5/prompts/*.txt, from this repo's own files
  e5rec.py run OUT [options] STEP...   (GPU) one engine load, the steps in order
      --orig           the original binary (default: the instrumented copy, which logs to OUT/events.jsonl)
      --repro          add --reproducible
      --dump           also layer tensors (first chunk) and the top 20 logits of every kept row
      --running N      --max-running N (default 1)
      STEP: NAME[+k=v...]     one greedy request of prompts/NAME.txt, 256 tokens (k=v goes to BGEN)
            A,B               two at once: B is sent when A has begun to decode (needs --running 2)
            NAME!prefill:S    STOP S seconds after BGEN        NAME!decode:N   BSTOP after N tokens
  e5rec.py python OUT              (GPU) Basalt's own Python server and original engine, with a tee between them:
                                   a request closed during a 60K+ prefill, one closed while decoding, what follows
  e5rec.py tee DIR -- CMD...       pass-through between a server and its engine: DIR/{stdin.bin,stdout.bin,io.tsv}

io.tsv: unix time, I (to the engine), O (from it) or E (its log), byte offset, byte length in
stdin.bin / stdout.bin / stderr.bin.
"""
import json, os, subprocess, sys, threading, time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
E5 = os.path.join(REPO, "scratch/e5")
PROMPTS = os.path.join(E5, "prompts")
COPY = os.path.join(E5, "basalt-src/bin/basalt")
ENGINE = os.path.join(REPO, "scratch/e4/e4c3-engine.json")


def log(*a):
    print(time.strftime("[%H:%M:%S]"), *a, flush=True)


def vram():
    return int(subprocess.check_output(["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"]).split()[0])


class Rec:
    """The exact bytes of both directions, and an index with the time of each piece."""
    def __init__(self, d):
        os.makedirs(d, exist_ok=True)
        self.f = {"I": open(os.path.join(d, "stdin.bin"), "wb"), "O": open(os.path.join(d, "stdout.bin"), "wb"),
                  "E": open(os.path.join(d, "stderr.bin"), "wb")}
        self.at, self.ix, self.mu = {"I": 0, "O": 0, "E": 0}, open(os.path.join(d, "io.tsv"), "w", buffering=1), threading.Lock()

    def note(self, w, b):
        with self.mu:
            self.f[w].write(b)
            self.f[w].flush()
            self.ix.write(f"{time.time():.6f}\t{w}\t{self.at[w]}\t{len(b)}\n")
            self.at[w] += len(b)


class Engine:
    def __init__(self, out, orig=False, extra=(), env=None, running=1):
        e = json.load(open(ENGINE))
        argv = list(e["argv"])
        argv[argv.index("--max-running") + 1] = str(running)
        if not orig:
            argv[0] = COPY
        self.rec, self.lines, self.cv = Rec(out), [], threading.Condition()
        t = time.time()
        self.p = subprocess.Popen(argv + list(extra), cwd=e["cwd"], env={**os.environ, **e["env"], **(env or {})},
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        threading.Thread(target=self.pump, daemon=True).start()
        threading.Thread(target=self.pump_log, daemon=True).start()
        self.wait(lambda l: l.startswith("READY"), 0, 180)
        log(f"engine ready in {time.time() - t:.1f}s, VRAM {vram()} MiB")

    def pump(self):
        for l in self.p.stdout:
            self.rec.note("O", l)
            with self.cv:
                self.lines.append((time.time(), l.decode(errors="replace").rstrip("\n")))
                self.cv.notify_all()
        with self.cv:
            self.lines.append((time.time(), "EOF"))
            self.cv.notify_all()

    def pump_log(self):
        for l in self.p.stderr:
            self.rec.note("E", l)

    def send(self, line, body=b""):
        b = line.encode() + b"\n" + body
        self.rec.note("I", b)
        self.p.stdin.write(b)
        self.p.stdin.flush()
        return time.time()

    def wait(self, pred, since, limit=300):
        """The first line at index >= since that satisfies pred: (index, time, line)."""
        end = time.time() + limit
        with self.cv:
            i = since
            while True:
                for i in range(i, len(self.lines)):
                    t, l = self.lines[i]
                    if pred(l):
                        return i, t, l
                    if l == "EOF" or l.startswith(("ERR", "BWAIT")):
                        raise SystemExit(f"the engine said {l!r}")
                i = len(self.lines)
                if not self.cv.wait(max(0.01, end - time.time())) and time.time() > end:
                    raise SystemExit("no answer from the engine")

    def quit(self):
        self.send("QUIT")
        self.p.stdin.close()
        self.p.wait(60)


class Request:
    def __init__(self, e, step, slot=0):
        name, *kv = step.split("+")
        self.e, self.name, self.slot, body = e, name, slot, open(os.path.join(PROMPTS, name + ".txt"), "rb").read()
        self.at = len(e.lines)
        e.send(f"PROMPT {len(body)}", body)
        self.h, self.n = map(int, e.wait(lambda l: l.startswith("PROMPT "), self.at)[2].split()[1:3])
        e.send(f"PMATCH {self.h}")
        self.match = e.wait(lambda l: l.startswith(f"PMATCH {self.h}"), self.at)[2]
        self.t = e.send(" ".join([f"BGEN {slot} 256", *kv, f"#{self.h}"]))

    def tokens(self):
        return [int(x) for t, l in self.e.lines[self.at:] if l.startswith(f"BT {self.slot} ") for x in l.split()[2:]]

    def first(self, n=1):
        while len(self.tokens()) < n:
            with self.e.cv:
                self.e.cv.wait(1)

    def end(self):
        # a request stopped while its prompt is read never reaches the slot: BADM <slot> 0 is its last line
        i, t, l = self.e.wait(lambda l: l.startswith(f"BDONE {self.slot} ") or l == f"BADM {self.slot} 0", self.at)
        ls = [x for x in self.e.lines[self.at:i + 1]]
        w = l.split() if l.startswith("BDONE") else ["", "", "0", "stopped_in_prefill", "0"] + ["0"] * 6
        first = next((x for x, y in ls if y.startswith(f"BT {self.slot} ")), None)
        done = next((y.split() for x, y in ls if y.startswith("DONE ")), None)
        reused = next((int(y.split()[1]) for x, y in ls if y.startswith("REUSED ")), 0)
        toks = self.tokens()
        self.e.send(f"PFREE {self.h}")
        f = {"name": self.name, "slot": self.slot, "prompt_tokens": self.n, "reused": reused, "tokens": toks,
             "finish": w[3], "bgen_at": self.t, "first_token_s": first and round(first - self.t, 4), "end_s": round(t - self.t, 4),
             "prefill_ms": done and float(done[3]), "decode_ms": float(w[4]), "accepted": int(w[5]), "offered": int(w[6]),
             "windows": int(w[7]), "hits": int(w[8]), "lookups": int(w[9]), "offloaded": int(w[10]), "vram_mib": vram(),
             "pmatch": self.match, "last_line": l}
        log(f"{self.name}: prompt {self.n} reused {reused} out {len(toks)} {w[3]} ttft {f['first_token_s']} "
            f"decode {len(toks) / max(1e-9, f['decode_ms']) * 1000:.0f} tok/s accepted {w[5]}/{w[6]} hits {w[8]}/{w[9]} VRAM {f['vram_mib']}")
        return f


def run(out, a):
    flag = lambda n: n in a and (a.remove(n) or True)
    orig, repro, dump = flag("--orig"), flag("--repro"), flag("--dump")
    running = 1
    if "--running" in a:
        i = a.index("--running")
        running = int(a[i + 1])
        del a[i:i + 2]
    out = os.path.abspath(out)
    os.makedirs(os.path.join(out, "tensors") if dump else out, exist_ok=True)
    env = {} if orig else {"BASALT_E5_LOG": os.path.join(out, "events.jsonl")}
    if dump and not orig:
        env["BASALT_E5_DUMP"] = os.path.join(out, "tensors")
    e = Engine(out, orig, ["--reproducible"] if repro else [], env, running)
    if not repro:
        e.send("STATS")               # as the Python server does: CONV, XSLOT and XMAP lines
    res = []
    for step in a:
        if "," in step:
            x, y = step.split(",")
            r1 = Request(e, x, 0)
            r1.first()
            r2 = Request(e, y, 1)
            res += [r1.end(), r2.end()]
        elif "!" in step:
            x, how = step.split("!")
            kind, n = how.split(":")
            r = Request(e, x)
            if kind == "prefill":
                time.sleep(float(n))
                t = e.send("STOP")
            else:
                r.first(int(n))
                t = e.send(f"BSTOP {r.slot}")
            f = r.end()
            f.update(cancel=how, cancel_at=t, cancel_to_bdone_s=round(r.t + f["end_s"] - t, 4))
            res.append(f)
        else:
            res.append(Request(e, step).end())
    e.quit()
    json.dump({"binary": "original" if orig else "copy", "reproducible": repro, "running": running, "requests": res},
              open(os.path.join(out, "requests.json"), "w"), indent=1)


def tee(d, cmd):
    if "--serve" not in cmd:
        os.execv(cmd[0], cmd)
    rec = Rec(d)
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE)   # the log stays the server's

    def pump_in():
        try:
            while b := os.read(0, 1 << 20):
                rec.note("I", b)
                p.stdin.write(b)
                p.stdin.flush()
            p.stdin.close()
        except OSError:
            pass
    threading.Thread(target=pump_in, daemon=True).start()
    for l in p.stdout:
        rec.note("O", l)
        sys.stdout.buffer.write(l)
        sys.stdout.buffer.flush()
    sys.exit(p.wait())


def python_server(out):
    """C2 extra. The client is e4c3.py's: chat() closes its socket after some seconds or some chunks."""
    sys.path.insert(0, os.path.join(REPO, "tools"))
    import e4c3
    out = os.path.abspath(out)
    os.makedirs(out, exist_ok=True)
    wrap, port, slog = os.path.join(out, "engine"), e4c3.PY_PORT, os.path.join(out, "server.log")
    open(wrap, "w").write(f'#!/bin/sh\nexec {sys.executable} {os.path.abspath(__file__)} tee {out} -- {e4c3.BASALT}/bin/basalt "$@"\n')
    os.chmod(wrap, 0o755)
    cmd = [f"{e4c3.BASALT}/.venv/bin/python", "-m", "serve.server", "--engine-bin", wrap, "--model", e4c3.MODEL, *e4c3.PY_FLAGS,
           "--host", "127.0.0.1", "--port", str(port), "--api-key-file", e4c3.KEYFILE]
    p = subprocess.Popen(cmd, cwd=e4c3.BASALT, stdin=subprocess.DEVNULL, stdout=open(slog, "wb"), stderr=subprocess.STDOUT)
    res = []

    def ask(what, name, **close):
        text = open(os.path.join(PROMPTS, name + ".txt")).read()
        sys_, user = text.split("<|im_start|>system\n")[1].split("<|im_end|>\n<|im_start|>user\n", 1)
        user = user.rsplit("<|im_end|>\n<|im_start|>assistant", 1)[0]
        t = time.time()
        _, f = e4c3.chat(port, {"model": "qwen4-35b-a3b-nvfp4", "stream": True, "stream_options": {"include_usage": True}, "temperature": 0,
                                "max_completion_tokens": 256, "messages": [{"role": "system", "content": sys_}, {"role": "user", "content": user}]}, **close)
        res.append({"what": what, "prompt_name": name, "sent_at": t, **f})
        log(what, {k: v for k, v in f.items() if k != "timings"}, "cached", (f.get("timings") or {}).get("cache_n"))
    try:
        end = time.time() + 180
        while "weights  loaded" not in open(slog, errors="replace").read():
            if p.poll() is not None or time.time() > end:
                raise SystemExit("the server did not start: " + open(slog, errors="replace").read()[-1500:])
            time.sleep(0.3)
        log("python server ready")
        ask("cancel_prefill", "p64k", close_after_s=6)
        ask("next_after_prefill_cancel", "p500")
        ask("same_prompt_again", "p64k")
        ask("cancel_decode", "p4k", stop_after=40)
        ask("next_after_decode_cancel", "p500")
        ask("same_prompt_again_2", "p4k")
    finally:
        p.terminate()
        p.wait(60)
    json.dump({"binary": "original", "requests": res}, open(os.path.join(out, "client.json"), "w"), indent=1)


def prompts():
    """Fixed texts of this repo at a fixed commit, cut to size with the engine's own chat template marks."""
    os.makedirs(PROMPTS, exist_ok=True)
    git = lambda *x: subprocess.check_output(["git", "-C", REPO, *x], text=True)
    rev = "12b7cad"
    src = [f for f in git("ls-tree", "-r", "--name-only", rev).split() if f.endswith(".rs")]
    text = {f: git("show", f"{rev}:{f}") for f in src + ["RESULTS.md"]}
    chat = lambda sys_, user: f"<|im_start|>system\n{sys_}<|im_end|>\n<|im_start|>user\n{user}<|im_end|>\n<|im_start|>assistant\n<think>\n"
    base = "You are a careful senior Rust engineer. Answer in English."
    every = "".join(f"\n// ==== {f}\n{text[f]}" for f in src)
    cpt = 3.6      # rough characters per token; the counts below are tuned with the engine's own PROMPT answers
    cut = lambda s, at, n: s[at:at + int(n * cpt)]
    w = {"p500": chat(base, "Explain this Rust code step by step, then list three possible bugs.\n" + cut(every, 0, 465)),
         "p4k": chat(base + " Task A.", "Repeat the first function below word for word, then explain it.\n" + cut(every, 40000, 4240)),
         "p32k": chat(base + " Task B.", "Summarize what these files do, file by file.\n" + cut(every, 100000, 38000)),
         "p100k": chat(base + " Task C.", "Write a review of this code base: structure, risks, tests.\n" + cut(every, 240000, 108400))}
    shared = cut(every, 640000, 36000)
    w["k30_a"] = chat(base + " Task D.", shared + "\nQuestion: what does the first file do?")
    w["k30_b"] = chat(base + " Task D.", shared + "\nQuestion: which of these files has the most error handling?")
    w["k30_sys"] = chat(base + " Task E, a changed first system message.", shared + "\nQuestion: what does the first file do?")
    # what a client sends next: the first request, the reply it got, a new user turn
    follow = "\n</think>\n\nIt defines a part of the agent.<|im_end|>\n<|im_start|>user\n{}<|im_end|>\n<|im_start|>assistant\n<think>\n"
    w["k30_next"] = w["k30_a"] + follow.format("Which errors can its functions return?")
    w["k30_next2"] = w["k30_a"] + follow.format("Write a unit test for its first function.")
    w["p64k"] = chat(base + " Task F.", "List the public functions in these files.\n" + cut(every, 780000, 69000))
    print("source chars", len(every))
    for n, s in w.items():
        open(os.path.join(PROMPTS, n + ".txt"), "w").write(s)
        print(n, len(s.encode()), "bytes")


if __name__ == "__main__":
    a = sys.argv[1:] or ["help"]
    if a[0] == "prompts":
        prompts()
    elif a[0] == "run":
        run(a[1], a[2:])
    elif a[0] == "python":
        python_server(a[1])
    elif a[0] == "tee":
        tee(a[1], a[3:])
    else:
        sys.exit(__doc__)
