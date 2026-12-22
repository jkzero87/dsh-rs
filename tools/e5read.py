#!/usr/bin/env python3
"""CPU readers and checks of the E5 recordings (docs/e5-recordings.md). Standard library only.

  e5read.py c1|c4|c5|c3|c2|c2x     check one recording; exit 1 on the first failure
  e5read.py all                    every recording that is there
  e5read.py finish-c1|finish-c3|finish-c2   after recording: write c1/reference/, c3/timeline.jsonl, c2/*/trace.jsonl
  e5read.py baseline               the table of speeds and rates, from c4
"""
import array, hashlib, json, math, os, shutil, sys

E5 = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scratch/e5")
LAYERS, EXPERTS, TOPK = 40, 256, 8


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
    """io.tsv and the .bin files -> [(unix time, 'I', 'O' or 'E', bytes)], every byte accounted for."""
    names = {"I": "stdin.bin", "O": "stdout.bin", "E": "stderr.bin"}      # E only where the recorder ran the engine itself
    data = {w: open(os.path.join(run, n), "rb").read() for w, n in names.items() if os.path.exists(os.path.join(run, n))}
    at, out = dict.fromkeys(data, 0), []
    for l in open(os.path.join(run, "io.tsv")):
        t, w, off, n = l.split("\t")
        need(int(off) == at[w], f"{run}/io.tsv: a gap at {w} {off}")
        out.append((float(t), w, data[w][at[w]:at[w] + int(n)]))
        at[w] += int(n)
    need(all(at[w] == len(data[w]) for w in at) and at["I"] and at["O"], f"{run}: io.tsv does not cover the bytes")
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
    """One request's decode experts: entries (rows x 8 per layer) by where they ran, bytes and times."""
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
                need(sum(c for _, c, _ in e["use"]) == e["rows"] * TOPK, "c4: prompt experts cover rows x 8")
        need(all(l == list(range(LAYERS)) for l in steps.values()), "c4: every step has layers 0 to 39 in order")
        wins = [e["win"] for e in es if e["ev"] == "window"]
        need(wins == sorted(steps), f"c4 {r['name']}: the windows and the expert steps are the same steps")
        chunks = {e["pos"]: e for e in es if e["ev"] == "chunk"}
        for pos, ch in chunks.items():
            pe = [e for e in es if e["ev"] == "pexperts" and e["pos"] == pos]
            ms = [e["ms"] for e in es if e["ev"] == "layer_ms" and e["pos"] == pos]
            need(sorted(e["layer"] for e in pe) == list(range(LAYERS)), f"c4 {r['name']}: prompt experts of every layer")
            need(len(ms) == 1 and len(ms[0]) == LAYERS and 0 < sum(ms[0]) <= 1.02 * (ch["t1"] - ch["t0"]), "c4: layer times")
        need(chunks, f"c4 {r['name']}: no prompt chunk")
        # the engine's counts leave out the windows that read the prompt's last tokens
        tail = {e["win"] for e in es if e["ev"] == "window" and e["kind"] == "prompt_tail"}
        f = c4_facts(e for e in es if e.get("win") not in tail)
        need(f["vram"] == r["hits"], f"c4 {r['name']}: VRAM entries {f['vram']}, the engine counted {r['hits']}")
        need(f["vram"] + f["cpu"] == r["lookups"], f"c4 {r['name']}: lookups")
        need(f["pcie"] == r["offloaded"], f"c4 {r['name']}: PCIe entries")
    need(sum(e["ev"] == "swaps" for e in ev), "c4: no swap rounds")
    print(f"c4 ok: {len(reqs)} requests, {n} layer steps; VRAM, CPU and PCIe entries equal the engine's own counts")


# ---- C3 ----------------------------------------------------------------------------------------------
def finish_c3():
    """c3/timeline.jsonl: the memory events, the engine's memory lines and its log lines on one clock (Unix seconds)."""
    run = os.path.join(E5, "c3")
    ev = jsonl(f"{run}/events.jsonl")
    base = ev[0]["unix_ms"] - ev[0]["t"]
    rows = [((base + e["t0"]) / 1000, {"what": "kv_" + e["op"], **{k: v for k, v in e.items() if k not in ("ev", "op")}})
            for e in ev if e["ev"] == "kv"]
    for t, w, b in protocol(run):
        l = b.decode(errors="replace").strip()
        if w == "O" and l.startswith(("PROMPT ", "PMATCH ", "RESUME ", "REUSED ", "CONV ", "BDONE ")):
            rows.append((t, {"what": "line", "text": l}))
        elif w == "E" and ("conversation cache: the outgoing" in l or "conversation cache: restored" in l):
            rows.append((t, {"what": "log", "text": l}))
    with open(f"{run}/timeline.jsonl", "w") as f:
        for t, d in sorted(rows, key=lambda x: x[0]):
            f.write(json.dumps({"unix": round(t, 4), **d}) + "\n")


def c3():
    run = os.path.join(E5, "c3")
    reqs, tl = {r["name"]: r for r in requests(run)}, jsonl(f"{run}/timeline.jsonl")
    kv = [e for e in tl if e["what"].startswith("kv_")]
    need([e["unix"] for e in tl] == sorted(e["unix"] for e in tl), "c3: the timeline is in order")
    for e in kv:
        (c0, c1), (b0, b1), (s0, s1) = e["cells"], e["kv_bytes"], e["expert_slots"]
        grow = e["what"] == "kv_grow"
        need((c1 > c0 and b1 >= b0) if grow else (c1 < c0 and b1 <= b0), "c3: a grow grows, a release releases")
        if grow:
            need(s0 - s1 == len(e["evicted_experts"]), "c3: the slots a grow takes are the experts it evicts")
        need(e["vram_used"] < 16 * 2 ** 30, "c3: VRAM")
    need({e["what"] for e in kv} == {"kv_grow", "kv_release"}, "c3: both kinds of event")
    for a, b in zip(kv, kv[1:]):
        need(b["cells"][0] == a["cells"][1], "c3: the cells of one event are where the last one left them")
    shared = reqs["k30_a"]["prompt_tokens"] - 5         # up to the turn checkpoint, 5 tokens before the prompt's end
    need(reqs["k30_next"]["reused"] == reqs["k30_next2"]["reused"] == shared, "c3: a next turn reuses the checkpoint")
    need(reqs["k30_b"]["reused"] == reqs["k30_sys"]["reused"] == 0, "c3: no reuse past a change inside a message")
    text = " ".join(e.get("text", "") for e in tl)
    need(f"restored {shared} tokens" in text, "c3: one restore from RAM")
    print(f"c3 ok: {len(kv)} grow and release events, {len(tl)} timeline rows, {shared} tokens reused live and from RAM")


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


# ---- C2 ----------------------------------------------------------------------------------------------
def finish_c2():
    """c2/{two,cancel}/trace.jsonl: every batch in order, with the protocol lines that caused it (Unix seconds)."""
    for name in ("two", "cancel"):
        run = os.path.join(E5, "c2", name)
        ev, rows, wins, bgen = jsonl(f"{run}/events.jsonl"), [], {}, []
        base = ev[0]["unix_ms"] - ev[0]["t"]
        at = lambda ms: round((base + ms) / 1000, 4)
        for t, w, b in protocol(run):
            l = b.split(b"\n")[0].decode(errors="replace")
            if w != "E" and l.startswith(("PMATCH ", "BGEN ", "STOP", "BSTOP ", "RESUME ", "BADM ", "BDONE ")):
                rows.append({"start": round(t, 4), "end": round(t, 4), "kind": "line", "dir": w, "text": l})
                if l.startswith("BGEN "):
                    bgen.append((t, int(l.split()[1])))
        for e in ev:
            if e["ev"] == "chunk" and at(e["t0"]) >= bgen[0][0]:       # before it: the engine's warm-up
                slot = [s for t, s in bgen if t <= at(e["t0"]) + 0.001][-1]     # one prompt is read at a time
                rows.append({"start": at(e["t0"]), "end": at(e["t1"]), "kind": "prefill", "slot": slot, "pos": e["pos"],
                             "tokens": e["rows"], "completed": e["completed"]})
            elif e["ev"] == "window":
                wins.setdefault(e["win"], []).append(e)
        for w, es in wins.items():
            rows.append({"start": at(min(e["t0"] for e in es)), "end": at(max(e["t1"] for e in es)), "kind": "decode", "win": w,
                         "tokens": sum(e["rows"] for e in es),
                         "slots": [{"slot": e["slot"], "pos": e["pos"], "tokens": e["rows"], "kept": e["kept"],
                                    "reads_prompt": int(e["kind"] == "prompt_tail")} for e in es]})
        with open(f"{run}/trace.jsonl", "w") as f:
            for d in sorted(rows, key=lambda d: (d["start"], d["end"])):
                f.write(json.dumps(d) + "\n")


def c2():
    for name in ("two", "cancel"):
        run = os.path.join(E5, "c2", name)
        tr, reqs = jsonl(f"{run}/trace.jsonl"), requests(run)
        b = [e for e in tr if e["kind"] != "line"]
        for x, y in zip(b, b[1:]):
            need(y["start"] >= x["end"] - 0.002, f"c2 {name}: two batches overlap at {y['start']}")
        steps = {}
        for e in jsonl(f"{run}/events.jsonl"):
            if e["ev"] == "experts" and e["layer"] == 0:
                steps[e["win"]] = e["rows"]
        dec = [e for e in b if e["kind"] == "decode"]
        need({e["win"]: e["tokens"] for e in dec} == steps, f"c2 {name}: the batches and the model's steps have the same rows")
        kept = sum(s["kept"] for e in dec for s in e["slots"] if not s["reads_prompt"])
        need(kept == sum(len(r["tokens"]) for r in reqs), f"c2 {name}: the kept rows are the replies")
        read = sum(e["tokens"] for e in b if e["kind"] == "prefill" and e["completed"]) + \
            sum(s["kept"] for e in dec for s in e["slots"] if s["reads_prompt"])
        due = sum(r["prompt_tokens"] - r["reused"] - 1 for r in reqs if r["finish"] != "stopped_in_prefill")
        need(read == due, f"c2 {name}: prompt tokens read {read}, expected {due}")
        both = sum(len(e["slots"]) == 2 for e in dec)
        need(both > 0 if name == "two" else both == 0, f"c2 {name}: batches with two slots: {both}")
        if name == "cancel":
            need([r["finish"] for r in reqs] == ["stopped_in_prefill", "length", "cancel", "length"], "c2: how the four ended")
            need([e["completed"] for e in b if e["kind"] == "prefill"].count(0) == 1, "c2: one prefill was cut")
        print(f"c2 {name} ok: {len(b)} batches in order ({len(b) - len(dec)} prefill, {len(dec)} decode, {both} with two slots)")


def c2x():
    """Basalt's Python server: what it sends on a cancel, how long the engine takes, what the next request gets."""
    p = protocol(os.path.join(E5, "c2/python"))
    res = {r["what"]: r for r in json.load(open(os.path.join(E5, "c2/python/client.json")))["requests"]}
    # stdin in commands: a PROMPT line is followed by its byte count of text
    raw, starts, n = b"".join(b for _, w, b in p if w == "I"), [], 0
    for t, w, b in p:
        if w == "I":
            starts.append((n, t))
            n += len(b)
    cmds, i = [], 0
    while i < len(raw):
        j = raw.index(b"\n", i)
        l = raw[i:j].decode()
        cmds.append(([t for a, t in starts if a <= i][-1], l))
        i = j + 1 + (int(l.split()[1]) if l.startswith("PROMPT ") else 0)
    out = [(t, b.decode(errors="replace").strip()) for t, w, b in p if w == "O"]
    after = lambda t, *starts_: next((u, l) for u, l in out if u >= t and l.startswith(starts_))
    stop, bstop = [t for t, l in cmds if l == "STOP"], [t for t, l in cmds if l.startswith("BSTOP")]
    need(len(stop) == len(bstop) == 1, "c2x: one STOP and one BSTOP")
    t1, l1 = after(stop[0], "BADM", "BDONE")
    t2, l2 = after(bstop[0], "BADM", "BDONE")
    need(l1 == "BADM 0 0" and " cancel " in l2 and l2.startswith("BDONE 0 "), f"c2x: the ends are {l1!r} and {l2!r}")
    order = [l.split()[0] for t, l in cmds if t >= stop[0]][:5]
    need(order == ["STOP", "PROMPT", "PFREE", "PMATCH", "BGEN"], f"c2x: commands after the cancel: {order}")
    for k in ("next_after_prefill_cancel", "next_after_decode_cancel", "same_prompt_again", "same_prompt_again_2"):
        need(res[k]["status"] == 200 and res[k]["done"] and res[k]["out"] == 256, f"c2x: {k} is a whole reply")
    print(f"c2x ok: close to STOP {1000 * (stop[0] - res['cancel_prefill']['closed_at']):.0f} ms, STOP to '{l1}' {t1 - stop[0]:.2f} s; "
          f"close to BSTOP {1000 * (bstop[0] - res['cancel_decode']['closed_at']):.0f} ms, BSTOP to BDONE {1000 * (t2 - bstop[0]):.0f} ms; "
          f"next first token {res['next_after_prefill_cancel']['ttft_s']:.2f} s and {res['next_after_decode_cancel']['ttft_s']:.2f} s")


def baseline():
    run = os.path.join(E5, "c4")
    reqs = requests(run)
    print("| prompt tokens | first token (s) | prefill (tok/s) | decode (tok/s) | expert hit rate, decode | drafts accepted | VRAM (MiB) |")
    print("|---|---|---|---|---|---|---|")
    for r in reqs:
        print(f"| {r['prompt_tokens']} | {r['first_token_s']:.2f} | {r['prompt_tokens'] / r['prefill_ms'] * 1000:.0f} | "
              f"{len(r['tokens']) / r['decode_ms'] * 1000:.0f} | {100 * r['hits'] / r['lookups']:.1f}% | "
              f"{r['accepted']}/{r['offered']} ({100 * r['accepted'] / r['offered']:.0f}%) | {r['vram_mib']} |")


if __name__ == "__main__":
    a = sys.argv[1:] or ["help"]
    known = {k: v for k, v in globals().items() if k in ("c1", "c4", "c5", "c3", "c2", "c2x")}
    if a[0] == "finish-c1":
        finish_c1()
    elif a[0] == "finish-c3":
        finish_c3()
    elif a[0] == "finish-c2":
        finish_c2()
    elif a[0] == "baseline":
        baseline()
    elif a[0] == "all":
        for k in known:
            if os.path.isdir(os.path.join(E5, {"c5": "c4", "c2x": "c2/python"}.get(k, k))):
                known[k]()
    elif a[0] in known:
        known[a[0]]()
    else:
        sys.exit(__doc__)
