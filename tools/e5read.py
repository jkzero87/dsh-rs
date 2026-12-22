#!/usr/bin/env python3
"""CPU readers and checks of the E5 recordings (docs/e5-recordings.md). Standard library only.

  e5read.py c1|c4|c5|c3|c2|c2x     check one recording; exit 1 on the first failure
  e5read.py all                    every recording that is there
  e5read.py finish-c1              after recording: write c1/reference/ from the two equal runs
"""
import array, hashlib, json, math, os, shutil, sys

E5 = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scratch/e5")
LAYERS, EXPERTS, TOPK = 40, 256, 10


def need(ok, what):
    if not ok:
        raise SystemExit(f"FAIL: {what}")


def jsonl(path):
    out = [json.loads(l) for l in open(path)]
    need(out, f"{path} is empty")
    return out


def requests(run):
    r = json.load(open(os.path.join(run, "requests.json")))["requests"]
    need(r, f"{run}: no requests")
    return r


def protocol(run):
    """io.tsv + stdin.bin + stdout.bin -> [(unix time, 'I' or 'O', bytes)], every byte accounted for."""
    data = {w: open(os.path.join(run, n), "rb").read() for w, n in (("I", "stdin.bin"), ("O", "stdout.bin"))}
    at, out = {"I": 0, "O": 0}, []
    for l in open(os.path.join(run, "io.tsv")):
        t, w, off, n = l.split("\t")
        need(int(off) == at[w], f"{run}/io.tsv: a gap at {w} {off}")
        out.append((float(t), w, data[w][at[w]:at[w] + int(n)]))
        at[w] += int(n)
    need(all(at[w] == len(data[w]) > 0 for w in at), f"{run}: io.tsv does not cover the bytes")
    return out


def bf16(path):
    """A bf16 file as floats (row major)."""
    u = array.array("H")
    u.frombytes(open(path, "rb").read())
    w = array.array("I", (x << 16 for x in u))
    return array.array("f", w.tobytes())


def sha(path):
    return hashlib.sha256(open(path, "rb").read()).hexdigest()


def by_request(events, reqs):
    """The events between one prompt event and the next, one list per request (requests one at a time)."""
    cuts = [i for i, e in enumerate(events) if e["ev"] == "prompt"] + [len(events)]
    need(len(cuts) == len(reqs) + 1, f"{len(cuts) - 1} prompt events for {len(reqs)} requests")
    return [events[a:b] for a, b in zip(cuts, cuts[1:])]


# ---- C1 ----------------------------------------------------------------------------------------------
CLOCK = ("t", "t0", "t1", "unix_ms", "plan_ms", "cpu_ms", "vram_used")


def bt_bp(run):
    return [l for l in open(os.path.join(run, "stdout.bin"), errors="replace") if l.startswith(("BT ", "BP "))]


def finish_c1():
    c1 = os.path.join(E5, "c1")
    a, b, o = (os.path.join(c1, r) for r in ("run1", "run2", "orig"))
    ea, eb = (jsonl(os.path.join(r, "events.jsonl")) for r in (a, b))
    strip = lambda es: [{k: v for k, v in e.items() if k not in CLOCK} for e in es]
    # the swap rounds run beside the windows' worker: compared per kind, each kind in its own order
    for k in sorted({e["ev"] for e in ea} - {"start"}):
        x, y = ([e for e in strip(es) if e["ev"] == k] for es in (ea, eb))
        need(x == y, f"run1 and run2 differ in their {k} events")
        print(f"run1 == run2: {len(x)} {k} events")
    need(bt_bp(a) == bt_bp(b), "run1 and run2 differ in tokens or logprobs")
    need(bt_bp(a) == bt_bp(o), "the copy and the original differ in tokens or logprobs")
    print(f"copy == original: {len(bt_bp(a))} BT and BP lines (tokens and top 20 logprobs)")
    ref = os.path.join(c1, "reference")
    shutil.rmtree(ref, ignore_errors=True)
    os.makedirs(ref)
    with open(os.path.join(ref, "requests.jsonl"), "w") as f, open(os.path.join(ref, "logits.jsonl"), "w") as g:
        for r, es in zip(requests(a), by_request(ea, requests(a))):
            ids = es[0]["ids"]
            f.write(json.dumps({"name": r["name"], "input": ids, "output": r["tokens"]}) + "\n")
            rows = sorted((e for e in es if e["ev"] == "logits" and e["pos"] >= len(ids) - 1), key=lambda e: e["pos"])
            for i, e in enumerate(rows):
                g.write(json.dumps({"name": r["name"], "step": i, "pos": e["pos"], "ids": e["ids"], "logits": e["logits"]}) + "\n")
    full = {-1, 0, LAYERS // 2, LAYERS - 1}
    with open(os.path.join(ref, "layers.jsonl"), "w") as f:
        for e in (e for e in ea if e["ev"] == "tensor"):
            x, y = (os.path.join(r, "tensors", e["file"]) for r in (a, b))
            s = sha(x)
            need(s == sha(y), f"run1 and run2 differ in {e['file']}")
            keep = e["layer"] in full
            if keep:
                shutil.copy(x, ref)
            f.write(json.dumps({"layer": e["layer"], "shape": e["shape"], "dtype": "bf16", "sha256": s,
                                "file": e["file"] if keep else None}) + "\n")
    print("run1 == run2: every layer tensor")
    for r in (a, b):
        shutil.rmtree(os.path.join(r, "tensors"))      # made by this recording; the reference keeps the checksums


def c1():
    ref = os.path.join(E5, "c1/reference")
    reqs, lg = jsonl(f"{ref}/requests.jsonl"), jsonl(f"{ref}/logits.jsonl")
    need([r["name"] for r in reqs] == ["p500", "p4k", "p32k", "p100k"], "c1: the four prompts")
    for r in reqs:
        rows = [e for e in lg if e["name"] == r["name"]]
        need(len(r["output"]) == len(rows) == 256, f"c1 {r['name']}: 256 tokens and 256 logit rows")
        for i, e in enumerate(rows):
            need(e["step"] == i and e["pos"] == len(r["input"]) - 1 + i, f"c1 {r['name']}: step {i} position")
            need(len(e["ids"]) == len(e["logits"]) == 20 and e["logits"] == sorted(e["logits"], reverse=True), "c1: 20 sorted logits")
            need(e["ids"][0] == r["output"][i], f"c1 {r['name']}: step {i} is not the largest logit")
    la = jsonl(f"{ref}/layers.jsonl")
    need([e["layer"] for e in la] == list(range(-1, LAYERS)), "c1: the input and every layer")
    n = 0
    for e in la:
        need(e["shape"][1] == 8192 and e["shape"][0] <= len(reqs[0]["input"]), "c1: tensor shape")
        if e["file"]:
            p = f"{ref}/{e['file']}"
            need(os.path.getsize(p) == 2 * e["shape"][0] * e["shape"][1] and sha(p) == e["sha256"], f"c1: {p}")
            need(all(map(math.isfinite, bf16(p))), f"c1: {p} is not finite")
            n += 1
    need(n == 4, "c1: four full tensors")
    x = bf16(f"{ref}/{la[0]['file']}")                   # the first layer's input: the embedding, 4 times over
    need(x[:2048] == x[2048:4096] == x[6144:8192], "c1: the first layer's input is the embedding in all 4 streams")
    print(f"c1 ok: {len(reqs)} prompts, {len(lg)} logit rows, {len(la)} layer checksums, {n} full tensors")


# ---- C4 ----------------------------------------------------------------------------------------------
def c4_facts(es):
    """One request's decode experts: entries (rows x 10 per layer) by where they ran, bytes and times."""
    f = {"vram": 0, "pcie": 0, "cpu": 0, "dropped": 0, "pcie_bytes": 0, "swaps": 0, "swap_bytes_in": 0, "swap_bytes_out": 0}
    for e in es:
        if e["ev"] == "experts":
            for i, k in zip(e["ids"], e["kind"]):
                f["dropped" if i < 0 else {0: "vram", 1: "pcie", -1: "cpu"}[k]] += 1
            f["pcie_bytes"] += e["pcie_bytes"]
        elif e["ev"] == "swaps":
            f["swaps"] += len(e["swaps"])
            f["swap_bytes_in"] += e["bytes_in"]
            f["swap_bytes_out"] += e["bytes_out"]
    return f


def c4():
    run = os.path.join(E5, "c4")
    reqs, ev = requests(run), jsonl(f"{run}/events.jsonl")
    n = 0
    for r, es in zip(reqs, by_request(ev, reqs)):
        steps = {}
        for e in es:
            if e["ev"] == "experts":
                need(len(e["ids"]) == len(e["kind"]) == e["rows"] * e["k"] and e["k"] == TOPK, "c4: ids per row")
                need(all(-1 <= i < EXPERTS for i in e["ids"]), "c4: expert ids")
                for t in range(e["rows"]):
                    row = [i for i in e["ids"][t * TOPK:(t + 1) * TOPK] if i >= 0]
                    need(len(set(row)) == len(row), "c4: a row routes to an expert once")
                steps.setdefault(e["win"], []).append(e["layer"])
                n += 1
            elif e["ev"] == "pexperts":
                need(sum(c for _, c, _ in e["use"]) == e["rows"] * TOPK, "c4: prompt experts cover rows x 10")
        need(all(l == list(range(LAYERS)) for l in steps.values()), "c4: every step has layers 0 to 39 in order")
        wins = [e["win"] for e in es if e["ev"] == "window"]
        need(wins == sorted(steps), f"c4 {r['name']}: the windows and the expert steps are the same steps")
        f = c4_facts(es)
        need(f["vram"] == r["hits"], f"c4 {r['name']}: VRAM entries {f['vram']}, the engine counted {r['hits']}")
        need(f["vram"] + f["cpu"] == r["lookups"], f"c4 {r['name']}: lookups")
        need(f["pcie"] == r["offloaded"], f"c4 {r['name']}: PCIe entries")
    need(sum(e["ev"] == "swaps" for e in ev), "c4: no swap rounds")
    print(f"c4 ok: {len(reqs)} requests, {n} layer steps; VRAM, CPU and PCIe entries equal the engine's own counts")


# ---- C5 ----------------------------------------------------------------------------------------------
def c5():
    run = os.path.join(E5, "c4")
    reqs, n, src = requests(run), 0, {}
    for r, es in zip(reqs, by_request(jsonl(f"{run}/events.jsonl"), reqs)):
        ids, out = es[0]["ids"], []
        w = [e for e in es if e["ev"] == "window" and e["kind"] == "decode"]
        for e in w:
            a, p = e["accepted"], e["proposed"]
            need(len(p) == e["rows"] - 1 and (e["src"] == "none") == (not p), "c5: proposals and source")
            need(e["pos"] == len(ids) - 1 + len(out), f"c5 {r['name']}: window position")
            need(e["in"] == (out[-1] if out else ids[-1]), "c5: a window starts from the last token")
            # greedy: the accepted proposals are the model's own tokens, and the next one is not
            need(e["out"][:a] == p[:a][:len(e["out"])], "c5: accepted proposals are the output")
            need(a == len(p) or len(e["out"]) <= a or e["out"][a] != p[a], "c5: the first rejected proposal differs")
            out += e["out"]
            s = src.setdefault(e["src"], [0, 0, 0])
            s[0] += 1
            s[1] += len(p)
            s[2] += a
        need(out == r["tokens"], f"c5 {r['name']}: the windows' tokens are the reply")
        need(sum(len(e["proposed"]) for e in w) == r["offered"], f"c5 {r['name']}: offered")
        need(sum(e["accepted"] for e in w) == r["accepted"], f"c5 {r['name']}: accepted")
        n += len(w)
    need(src.get("drafter") and src.get("lookup"), "c5: both sources")
    print(f"c5 ok: {n} steps; source: [steps, proposed, accepted] {src}")


if __name__ == "__main__":
    a = sys.argv[1:] or ["help"]
    known = {k: v for k, v in globals().items() if k in ("c1", "c4", "c5", "c3", "c2", "c2x")}
    if a[0] == "finish-c1":
        finish_c1()
    elif a[0] == "all":
        for k in known:
            if os.path.isdir(os.path.join(E5, {"c5": "c4", "c2x": "c2/python"}.get(k, k))):
                known[k]()
    elif a[0] in known:
        known[a[0]]()
    else:
        sys.exit(__doc__)
