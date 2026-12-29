#!/usr/bin/env python3
"""e5_talk.py - one real conversation through Basalt and basalt-e5 over the line protocol.

It reads the recorded prompts of handles LO..HI of a live Basalt recording (stdin.log by byte count, never
by line), then drives each engine once through the same prompts in order: the recorded header line plus the
body, read the "PROMPT <h> <n>" reply, "PMATCH <h>" and its reply, a greedy "BGEN 0 128 #<h>" (no keys),
read until "BDONE 0" or "BADM 0 0", "BSTOP 0", "PFREE <h>". INFO, PP and other lines are ignored; an ERR
line is a failure.

Per step it records n, resumed (the RESUME line), read ms (the third figure of the DONE line), the tokens
(all ids of the T and BT lines, in order; several per line are possible), tokens per second (from the BDONE
line) and the draft figures of BDONE (accepted, offered, windows). It runs four engines in order: Basalt with
--spec 0, basalt-e5 with --spec 0, Basalt with --spec 8 --suffix-draft 0 and basalt-e5 with --spec 8
--suffix-draft 0 (E5_MODE=serve and DSH_TOKENIZER_DIR for the rust ones), waiting for the card to hold no
compute process (type C only) between them. On stdout it prints one line per step (n, resumed and tok/s of the four, accepted/
offered/windows of the two with drafts, and three equal counts: rust 0 vs basalt 0, rust 8 vs rust 0, rust 8
vs basalt 8) and ends with TALK OK when every n and every resumed are the same in the four and Rust ended
every step with BDONE, else TALK DIFFERS. The rust 8 vs rust 0 count no longer counts in the verdict, since
the two starts hold different experts on the card; it is printed as information.

With --drafts-only it runs two starts instead, both basalt-e5 with --spec 8 --suffix-draft 0: the first with
E5_DRAFTS=0 (rust8off) and then without it (rust8on); E5_DRAFTS is cleared from the environment before every
other start. Per step it prints n, resumed and tok/s of both, the accepted/offered/windows of the second, and
the equal tokens from the start with the length of both texts; the last line is DRAFTS OK when in every step n
and resumed are the same, rust8off offered 0 drafts and the two texts are the same in full, else DRAFTS DIFFER.

With --sampled it runs two starts instead, both with --spec 8 --suffix-draft 0: basalt, then basalt-e5, every
step sampled with the keys "temperature=1.0 top_p=0.95 top_k=20". Basalt runs each step once; Rust runs each
step three times, sending PROMPT, PMATCH and BGEN again each time: no seed, seed=7 and seed=7. Per step it
prints n; the resumed of basalt and of the first rust run; the tok/s and the accepted/offered/windows of both;
"seeded equal", the equal tokens of the two seeded runs with their lengths; and "free equal", the equal tokens
of the free run and the first seeded one. The last line is SAMPLED OK when in every step n and resumed are the
same, the two seeded runs are the same in full, rust ended every run with BDONE and the free run differs from
the seeded one in at least 5 of the 7 steps, else SAMPLED DIFFER. It also writes texts.md with the text of
the seven free rust runs, decoded with the byte-level BPE vocabulary of scratch/e2/tok.

With --tools it runs two starts with --spec 8 --suffix-draft 0 --grammar on, basalt then basalt-e5, one run
per step, each with the recorded BGEN line of the step (all its keys, the grammar included, only the handle
changed) at max_new 3000. Every reply is decoded with the special tokens too (the added tokens of
token_type.json) and its tool calls counted: a call is <tool_call> ... </tool_call>, good when closed, with
one <function=NAME> whose NAME is one of the grammar's tools, every <parameter=P> a parameter of that tool
and every required one present. Per step it prints n, the resumed of both, the tokens, the finish word and
the tok/s of both and the calls good/total of both; the last line is TOOLS OK when n and resumed are the
same in the two, rust ended every step with BDONE and no "error" and every call of rust in a reply that
ended with "stop" is good, else TOOLS DIFFER. It writes the replies of both to texts.md. --tools --dry-run
prints the number of tools of each step instead of running.

With --daily it runs the same check as --tools - the same steps, the recorded BGEN lines, the same table and
texts.md - but both engines start with the daily flags: --model MODEL --max-context 131072 --kv int8
--drafter dflash2 --max-running 1 --gpu 0 --grammar on --prompt-cache 6 --serve; no --spec, no
--suffix-draft, no --adapt-swaps and no --reproducible. Its last lines are the total tokens and the total
decode seconds of each engine, then DAILY DONE; there is no verdict on the texts. --daily --dry-run prints
the two command lines and runs nothing.

The engine is driven through tools/e5_ref.py's Engine class (it reads lines, watches for silence and always
ends the engine); its send is for lines, so the prompt bodies go as raw bytes.

  e5_talk.py                run the real conversation (it needs the GPU)
  e5_talk.py --drafts-only  run the fair drafts check, rust8off vs rust8on (it needs the GPU)
  e5_talk.py --sampled      run the sampling check, basalt against three rust passes (it needs the GPU)
  e5_talk.py --tools        run the tool-grammar check, basalt against basalt-e5 (it needs the GPU)
  e5_talk.py --daily        run the daily speed check with the daily flags (it needs the GPU)
  e5_talk.py --dry-run      parse the recording only and print the steps with their token counts and sizes

The output (talk.jsonl and each engine's stderr) goes to $GPU_CHECK_DIR when set, else scratch/e5/talk.
"""
import argparse
import json
import os
import re
import signal
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)
import e5_ref
from e5_ref import Engine, Fail, _on_signal

REPO = os.path.dirname(HERE)
REC = os.path.join(REPO, "scratch/e4/live/20261220-221927-644408")
BIN = os.path.join(REPO, "scratch/e5/basalt-011-src/bin")
TOK_DIR = os.path.join(REPO, "scratch/e2/tok")
LO, HI = 12, 18                       # the handles to replay, in order
EXPECT_START, EXPECT_END = 8761, 16246  # the recorded token counts of handles LO and HI
MAX_NEW = 128                         # the greedy BGEN length
TOOLS_MAX_NEW = 3000                  # the BGEN length of the --tools check
SAMPLED_KEYS = "temperature=1.0 top_p=0.95 top_k=20"  # the BGEN keys of the --sampled check


def _prompt_length(line):
    """The <len> of a 'PROMPT <len> ...' header: the first word without '=' that is a number."""
    for word in line.split()[1:]:
        if b"=" in word:
            continue
        try:
            return int(word)
        except ValueError:
            continue
    return None


def parse_recording():
    """The recorded header line and body of each PROMPT handle LO..HI, in order.

    stdin.log is read by byte count: a 'PROMPT <len> ...' header line is followed by exactly <len> body
    bytes and the next command may start right after them. PROMPT and PROMPTI both take a handle, in order
    from 1.
    """
    path = os.path.join(REC, "stdin.log")
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError as e:
        raise Fail(f"cannot read {path}: {e}")
    steps, handle, pos, total = [], 0, 0, len(data)
    while pos < total:
        nl = data.find(b"\n", pos)
        if nl < 0:
            break
        line = data[pos:nl + 1]                    # the header line, its trailing \n included
        if line.startswith(b"PROMPTI"):
            handle += 1
            if LO <= handle <= HI:
                raise Fail(f"stdin.log handle {handle} is a PROMPTI, which this check does not drive")
            pos = nl + 1
            continue
        if line.startswith(b"PROMPT "):
            handle += 1
            length = _prompt_length(line)
            if length is None:
                raise Fail(f"stdin.log handle {handle}: no length in {line[:40]!r}")
            body_at = nl + 1
            body = data[body_at:body_at + length]
            if len(body) != length:
                raise Fail(f"stdin.log handle {handle}: the body is cut short")
            if LO <= handle <= HI:
                steps.append({"handle": handle, "header": line, "body": body})
            pos = body_at + length                 # the next command starts right after the body
            continue
        pos = nl + 1
    return steps


def prompt_token_counts(handles):
    """The 'PROMPT <handle> <n>' token counts of stdout.log for the given handles."""
    path = os.path.join(REC, "stdout.log")
    counts = {}
    try:
        with open(path, errors="replace") as f:
            for line in f:
                w = line.split()
                if len(w) == 3 and w[0] == "PROMPT" and w[1].isdigit() and w[2].isdigit():
                    h = int(w[1])
                    if h in handles:
                        counts[h] = int(w[2])
    except OSError as e:
        raise Fail(f"cannot read {path}: {e}")
    return counts


def load_prompts():
    """The prompts to replay, each with its recorded token count; the recorded counts must frame as told."""
    steps = parse_recording()
    counts = prompt_token_counts(set(range(LO, HI + 1)))
    missing = [h for h in range(LO, HI + 1) if h not in counts]
    if missing:
        raise Fail(f"stdout.log carries no PROMPT reply for handles {missing}")
    if counts[LO] != EXPECT_START or counts[HI] != EXPECT_END:
        raise Fail(f"the recorded token counts do not start at {EXPECT_START} and end at {EXPECT_END}: "
                   f"h={LO} is {counts[LO]}, h={HI} is {counts[HI]}")
    if len(steps) != HI - LO + 1:
        raise Fail(f"expected {HI - LO + 1} prompts (handles {LO}..{HI}), found {len(steps)}")
    for s in steps:
        s["n"] = counts[s["handle"]]
    return steps


def parse_tools_bgens(handles):
    """The recorded BGEN line of each given handle, keyed by the handle of its own #<h> suffix.

    stdin.log is walked with the byte count of parse_recording: a PROMPT body is skipped by its length, so
    its bytes never look like commands. The first BGEN line of a handle is the one of its step.
    """
    path = os.path.join(REC, "stdin.log")
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError as e:
        raise Fail(f"cannot read {path}: {e}")
    wanted = set(handles)
    found, pos, total = {}, 0, len(data)
    while pos < total:
        nl = data.find(b"\n", pos)
        if nl < 0:
            break
        line = data[pos:nl]
        if line.startswith(b"PROMPTI"):
            pos = nl + 1
            continue
        if line.startswith(b"PROMPT "):
            length = _prompt_length(line)
            if length is None:
                raise Fail(f"stdin.log: no length in {line[:40]!r}")
            pos = nl + 1 + length                 # the body is skipped by its length
            continue
        if line.startswith(b"BGEN "):
            m = re.search(rb"#(\d+)\s*$", line)
            if m:
                h = int(m.group(1))
                if h in wanted and h not in found:
                    found[h] = line
        pos = nl + 1
    return found


def tools_of_bgen(line):
    """Every tool of a recorded tools BGEN line as (name, properties, required), in order."""
    gtok = next((w for w in line.split() if w.startswith(b"grammar=")), None)
    if gtok is None:
        raise Fail("the recorded BGEN of the step carries no grammar")
    try:
        g = json.loads(gtok[len(b"grammar="):].decode("utf-8", errors="replace"))
    except ValueError as e:
        raise Fail(f"the recorded BGEN grammar is not JSON: {e}")
    out = []
    for t in g.get("tools") or []:
        fn = t.get("function", t) if isinstance(t, dict) else {}
        params = fn.get("parameters") or {}
        out.append((fn.get("name"), frozenset(params.get("properties") or {}),
                    list(params.get("required") or [])))
    return out


def make_decoder():
    """A token-ids to text decoder: the byte-level BPE of vocab.json, and the added tokens of token_type.json
    (type 3) decoded as the text they carry, so the special tokens come out too."""
    try:
        with open(os.path.join(TOK_DIR, "vocab.json")) as f:
            vocab = json.load(f)
        with open(os.path.join(TOK_DIR, "token_type.json")) as f:
            types = json.load(f)
    except (OSError, ValueError) as e:
        raise Fail(f"cannot read the tokenizer of {TOK_DIR}: {e}")
    id_to_text = {i: s for s, i in vocab.items()}
    u2b = {ch: b for b, ch in _bytes_to_unicode().items()}

    def decode(tokens):
        raw = bytearray()
        for tid in tokens:
            s = id_to_text.get(tid, "")
            if tid < len(types) and types[tid] == 3:
                raw += s.encode("utf-8", errors="replace")
            else:
                for ch in s:
                    b = u2b.get(ch)
                    if b is not None:
                        raw.append(b)
        return raw.decode("utf-8", errors="replace")

    return decode


def count_calls(text, tools):
    """The tool calls of one reply text as (good, total): every <tool_call> block, closed or not, is a call;
    one is good when it is closed, carries one <function=NAME> with NAME among the tools, every <parameter=P>
    is a parameter of that tool and every required parameter of the tool is present."""
    tool_map = {name: (props, required) for name, props, required in tools}
    good = total = 0
    pos = 0
    while True:
        start = text.find("<tool_call>", pos)
        if start < 0:
            break
        total += 1
        end = text.find("</tool_call>", start)
        if end < 0:
            pos = start + len("<tool_call>")      # not closed: counted, never good
            continue
        block = text[start + len("<tool_call>"):end]
        pos = end + len("</tool_call>")
        funcs = re.findall(r"<function=([^>\s]+)>", block)
        if len(funcs) != 1:
            continue
        info = tool_map.get(funcs[0])
        if info is None:
            continue
        props, required = info
        given = re.findall(r"<parameter=([^>\s]+)>", block)
        if any(p not in props for p in given):
            continue
        if any(r not in given for r in required):
            continue
        good += 1
    return good, total


def model_path():
    """The MODEL path of ~/bin/manifiestate_qwen4, the model the production server starts."""
    path = os.path.expanduser("~/bin/manifiestate_qwen4")
    try:
        with open(path, errors="replace") as f:
            for line in f:
                if line.startswith("MODEL="):
                    model = line[len("MODEL="):].strip()
                    if model:
                        return model
    except OSError:
        pass
    raise Fail(f"{path} carries no MODEL line")


def common_flags(model, spec, suffix):
    """The COMMON flags of tools/e5_check.sh, with --prompt-cache 6 instead of 0, this run's spec and suffix."""
    flags = ["--model", model, "--kv", "int8", "--max-context", "40960", "--gpu", "0", "--spec", str(spec),
             "--adapt-swaps", "0", "--reproducible", "--prompt-cache", "6", "--max-running", "1", "--serve"]
    if suffix is not None:
        flags += ["--suffix-draft", str(suffix)]
    return flags


def daily_flags(model):
    """The daily flags of the production start: the model, the 128K context, the kv, the pack's drafter, the
    grammar, the prompt cache and the server; no spec, no suffix-draft, no adapt-swaps, no reproducible."""
    return ["--model", model, "--max-context", "131072", "--kv", "int8", "--drafter", "dflash2",
            "--max-running", "1", "--gpu", "0", "--grammar", "on", "--prompt-cache", "6", "--serve"]


def _compute_holders(text):
    """The type-C processes of tools/gpu_compute.sh's rule in the -q -d PIDS output: one "PID NAME" string
    per Process ID/Type/Name block whose Type is C. Only type C counts; the desktop processes are type G
    or C+G and do not count."""
    pid = type_ = ""
    holders = []
    for line in text.splitlines():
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


def wait_card_free(max_s=60):
    """Wait until no type-C process holds the card (the rule of tools/gpu_compute.sh), at most max_s
    seconds. When nvidia-smi cannot answer (OSError, subprocess.SubprocessError or a non-zero exit, or
    empty output) the card counts as not free and the wait goes on."""
    end = time.time() + max_s
    while True:
        answered, holders = False, []
        try:
            done = subprocess.run(["nvidia-smi", "-i", "0", "-q", "-d", "PIDS"],
                                  capture_output=True, text=True, timeout=10)
            if done.returncode == 0 and done.stdout:
                answered = True
                holders = _compute_holders(done.stdout)
        except (OSError, subprocess.SubprocessError):
            pass
        if answered and not holders:
            return
        if time.time() >= end:
            raise Fail(f"the card is still held by {', '.join(holders) or 'unknown'} "
                       f"after {max_s}s; not starting the next engine")
        time.sleep(1)


def send_raw(eng, data, name):
    """Write raw bytes to the engine's stdin (Engine.send is for lines, and a prompt body is not a line)."""
    try:
        eng.proc.stdin.write(data)
        eng.proc.stdin.flush()
    except (BrokenPipeError, OSError):
        code = eng.proc.poll()
        raise Fail(f"{name}: the engine exited early (exit {code})" if code is not None
                   else f"{name}: cannot write to the engine")


def drive_prompt(eng, name, i, p, keys="", seed=None, recorded_bgen=None):
    """One prompt through the engine; returns its step record. With keys the BGEN carries them, and with a
    seed it carries seed=<seed> after them; without keys it is the greedy BGEN of the other modes. With a
    recorded_bgen line the BGEN is that line with its max_new replaced by TOOLS_MAX_NEW and its #<h> suffix
    replaced by the live handle."""
    send_raw(eng, p["header"] + p["body"], name)      # the recorded header line, then the body, as raw bytes
    handle = n = None
    while True:                                       # the PROMPT reply: "PROMPT <handle> <n>"
        line = eng.read_line()
        if line.startswith("PROMPT ERR"):
            raise Fail(f"{name} step {i}: {line}")
        w = line.split()
        if len(w) >= 3 and w[0] == "PROMPT" and w[1].isdigit() and w[2].isdigit():
            handle, n = int(w[1]), int(w[2])
            break
    eng.send(f"PMATCH {handle}")
    while True:                                       # its reply
        if eng.read_line().startswith(f"PMATCH {handle}"):
            break
    if recorded_bgen is not None:
        w = recorded_bgen.split()                     # only the handle changes, and the max_new
        w[2] = str(TOOLS_MAX_NEW).encode()
        w[-1] = f"#{handle}".encode()
        send_raw(eng, b" ".join(w) + b"\n", name)
    else:
        bgen = f"BGEN 0 {MAX_NEW}"
        if keys:
            bgen += f" {keys}"
        if seed is not None:
            bgen += f" seed={seed}"
        eng.send(f"{bgen} #{handle}")
    resumed, read_ms, tokens, tok_s, bdone = 0, None, [], None, False
    finish = None
    acc = off = win = None
    decode_ms = None                                   # the decode time of the BDONE line, for the --daily totals
    while True:
        line = eng.read_line()
        if not line:
            continue
        w = line.split()
        tag = w[0]
        if tag == "T" and len(w) > 1 and w[1].isdigit():
            tokens.append(int(w[1]))                 # Basalt sends its first token as "T <id>" before the DONE line
        elif tag == "BT" and len(w) > 2:
            tokens.extend(int(x) for x in w[2:] if x.isdigit())
        elif tag == "RESUME" and len(w) > 1 and w[1].lstrip("-").isdigit():
            resumed = int(w[1])
        elif tag == "DONE" and len(w) > 3:
            try:
                read_ms = float(w[3])
            except ValueError:
                pass
        elif line.startswith("BDONE 0"):
            bdone = True
            if len(w) > 3:
                finish = w[3]                         # the finish word: length, stop or error
            if len(w) > 4:
                try:
                    out_n, decode_ms = int(w[2]), float(w[4])
                    if decode_ms > 0:
                        tok_s = out_n / decode_ms * 1000.0
                except ValueError:
                    pass
            if len(w) > 7:                           # the draft figures: accepted, offered, windows
                try:
                    acc, off, win = int(w[5]), int(w[6]), int(w[7])
                except ValueError:
                    acc = off = win = None
            break
        elif line == "BADM 0 0":
            break
        # BADM 0 2, PP, INFO, REUSED, X* and other lines are ignored; read_line already raised on an ERR.
    eng.send("BSTOP 0")
    eng.send(f"PFREE {handle}")
    return {"step": i, "handle": handle, "recorded_n": p["n"], "n": n, "resumed": resumed,
            "read_ms": read_ms, "tokens": tokens, "tok_s": tok_s, "decode_ms": decode_ms, "bdone": bdone,
            "finish": finish, "acc": acc, "off": off, "win": win, "body": len(p["body"])}


def run_engine(name, binary, flags, env, prompts, outdir):
    """Drive one engine through every prompt; always ends it and keeps its stderr under its own name."""
    for key, value in env.items():
        os.environ[key] = value
    eng = Engine(binary, flags, outdir)
    steps = []
    try:
        eng.wait_ready()
        for i, p in enumerate(prompts, 1):
            steps.append(drive_prompt(eng, name, i, p))
    finally:
        eng.shutdown()
        ref, dst = os.path.join(outdir, "ref.err"), os.path.join(outdir, f"{name}.err")
        try:
            os.replace(ref, dst)
        except OSError:
            pass
    return steps


def fmt(x):
    if x is None:
        return "none"
    return f"{x:.1f}" if isinstance(x, float) else str(x)


def common_prefix(a, b, limit):
    """How many tokens the two runs share from the start, capped at limit; only information."""
    k = min(len(a), len(b), limit)
    eq = 0
    while eq < k and a[eq] == b[eq]:
        eq += 1
    return eq


def drafts_verdict(runs):
    """The per-step lines and the verdict of the --drafts-only mode: rust8off against rust8on."""
    ok = True
    for i in range(len(runs["rust8off"])):
        off, on = runs["rust8off"][i], runs["rust8on"][i]
        n = f"{off['n']} {on['n']}"
        resumed = f"{off['resumed']} {on['resumed']}"
        tok_s = f"{fmt(off['tok_s'])} {fmt(on['tok_s'])}"
        drafts = f"{fmt(on['acc'])}/{fmt(on['off'])}/{fmt(on['win'])}"
        eq = common_prefix(off["tokens"], on["tokens"], MAX_NEW)
        lens = f"{len(off['tokens'])}/{len(on['tokens'])}"
        print(f"step {i + 1}: n {n}  resumed {resumed}  tok_s {tok_s}  "
              f"accepted/offered/windows rust8on {drafts}  equal {eq}  lens {lens}")
        if off["n"] != on["n"] or off["resumed"] != on["resumed"]:
            ok = False
        if off["off"] != 0:
            ok = False                               # rust8off offers no draft at all
        if off["tokens"] != on["tokens"]:
            ok = False                               # the two texts are the same in full
    print("DRAFTS OK" if ok else "DRAFTS DIFFER")
    return 0


def _bytes_to_unicode():
    """The byte-to-unicode map of the byte-level BPE: the printable bytes keep themselves, the rest map
    above 255, as GPT-2's vocab does (the Ġ of a space among them)."""
    bs = list(range(ord("!"), ord("~") + 1))
    bs += list(range(ord("\u00a1"), ord("\u00ac") + 1))
    bs += list(range(ord("\u00ae"), ord("\u00ff") + 1))
    cs = bs[:]
    n = 0
    for b in range(256):
        if b not in bs:
            bs.append(b)
            cs.append(256 + n)
            n += 1
    return dict(zip(bs, (chr(c) for c in cs)))


def write_texts(outdir, free_steps):
    """texts.md under outdir: the text of the free rust runs, each id's token string mapped back to bytes
    (the inverse of the byte-to-unicode map), then UTF-8 with errors='replace'."""
    path = os.path.join(TOK_DIR, "vocab.json")
    try:
        with open(path) as f:
            vocab = json.load(f)
    except (OSError, ValueError) as e:
        raise Fail(f"cannot read {path}: {e}")
    id_to_text = {i: s for s, i in vocab.items()}
    u2b = {ch: b for b, ch in _bytes_to_unicode().items()}
    lines = ["# The seven free rust runs of e5_talk.py --sampled", ""]
    for i, s in enumerate(free_steps, 1):
        raw = bytearray()
        for tid in s["tokens"]:
            for ch in id_to_text.get(tid, ""):
                b = u2b.get(ch)
                if b is not None:
                    raw.append(b)
        lines += [f"## step {i}", "", raw.decode("utf-8", errors="replace"), ""]
    with open(os.path.join(outdir, "texts.md"), "w") as w:
        w.write("\n".join(lines))


def sampled_verdict(runs):
    """The per-step lines and the verdict of the --sampled mode: basalt against the three rust passes."""
    base = runs["basalt"]
    free, seeded1, seeded2 = runs["rust"]
    ok = True
    differ = 0
    for i in range(len(base)):
        b, f, s1, s2 = base[i], free[i], seeded1[i], seeded2[i]
        if not (b["n"] == f["n"] == s1["n"] == s2["n"]):
            ok = False                               # the prompt token counts agree
        if b["resumed"] != f["resumed"]:
            ok = False                               # basalt and the first rust run resume the same
        for r in (f, s1, s2):
            if not r["bdone"]:
                ok = False                           # rust ended every run with BDONE
        if s1["tokens"] != s2["tokens"]:
            ok = False                               # the two seeded runs are the same in full
        if f["tokens"] != s1["tokens"]:
            differ += 1                              # the free run differs from the seeded one
        seeded_eq = common_prefix(s1["tokens"], s2["tokens"], MAX_NEW)
        free_eq = common_prefix(f["tokens"], s1["tokens"], MAX_NEW)
        print(f"step {i + 1}: n {b['n']} {f['n']}  resumed {b['resumed']} {f['resumed']}  "
              f"tok_s {fmt(b['tok_s'])} {fmt(f['tok_s'])}  "
              f"accepted/offered/windows {fmt(b['acc'])}/{fmt(b['off'])}/{fmt(b['win'])} "
              f"{fmt(f['acc'])}/{fmt(f['off'])}/{fmt(f['win'])}  "
              f"seeded equal {seeded_eq} {len(s1['tokens'])}/{len(s2['tokens'])}  "
              f"free equal {free_eq}")
    if differ < 5:
        ok = False                                   # the free run differs in at least 5 of the 7 steps
    print("SAMPLED OK" if ok else "SAMPLED DIFFER")
    return 0


def run_sampled(steps):
    """The --sampled mode: two starts with --spec 8 --suffix-draft 0, basalt once per step and basalt-e5
    three times per step (no seed, seed=7, seed=7), then the verdict and texts.md."""
    outdir = os.environ.get("GPU_CHECK_DIR") or os.path.join(REPO, "scratch/e5/talk")
    os.makedirs(outdir, exist_ok=True)
    model = model_path()
    engines = [
        ("basalt", os.path.join(BIN, "basalt"), common_flags(model, 8, 0), {}),
        ("rust", os.path.join(BIN, "basalt-e5"), common_flags(model, 8, 0),
         {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR}),
    ]
    runs = {}
    try:
        for i, (name, binary, flags, env) in enumerate(engines):
            if i > 0:
                wait_card_free(60)                   # the free card between two engines
            for key in ("E5_MODE", "DSH_TOKENIZER_DIR", "E5_DRAFTS"):
                os.environ.pop(key, None)
            for key, value in env.items():
                os.environ[key] = value
            eng = Engine(binary, flags, outdir)
            out = []
            try:
                eng.wait_ready()
                if name == "basalt":
                    # Basalt runs each step once: the keys, no seed.
                    for j, p in enumerate(steps, 1):
                        out.append(drive_prompt(eng, name, j, p, keys=SAMPLED_KEYS))
                else:
                    # Rust runs each step three times, PROMPT, PMATCH and BGEN again each time: no seed,
                    # then seed=7 twice.
                    passes = ([], [], [])
                    for j, p in enumerate(steps, 1):
                        for k, seed in enumerate((None, 7, 7)):
                            passes[k].append(drive_prompt(eng, name, j, p, keys=SAMPLED_KEYS, seed=seed))
                    out = passes
            finally:
                eng.shutdown()
                ref, dst = os.path.join(outdir, "ref.err"), os.path.join(outdir, f"{name}.err")
                try:
                    os.replace(ref, dst)
                except OSError:
                    pass
            runs[name] = out
    except Fail as e:
        print(f"e5_talk: {e.reason}", file=sys.stderr)
        return 1
    write_texts(outdir, runs["rust"][0])
    return sampled_verdict(runs)


def write_tool_texts(outdir, runs, texts):
    """texts.md under outdir: the replies of both engines of every step, decoded with the special tokens."""
    lines = ["# The replies of e5_talk.py --tools", ""]
    for i in range(len(runs["basalt"])):
        lines += [f"## step {i + 1}", "", "### basalt", "", texts["basalt"][i], "",
                  "### basalt-e5", "", texts["rust"][i], ""]
    with open(os.path.join(outdir, "texts.md"), "w") as w:
        w.write("\n".join(lines))


def tools_table(runs):
    """The per-step lines of the table --tools and --daily share; it returns whether the verdict's checks hold."""
    base, rust = runs["basalt"], runs["rust"]
    ok = True
    for i in range(len(base)):
        b, r = base[i], rust[i]
        print(f"step {i + 1}: n {b['n']} {r['n']}  resumed {b['resumed']} {r['resumed']}  "
              f"tokens {len(b['tokens'])} {len(r['tokens'])}  finish {fmt(b['finish'])} {fmt(r['finish'])}  "
              f"tok_s {fmt(b['tok_s'])} {fmt(r['tok_s'])}  "
              f"calls {b['calls'][0]}/{b['calls'][1]} {r['calls'][0]}/{r['calls'][1]}")
        if b["n"] != r["n"] or b["resumed"] != r["resumed"]:
            ok = False                               # the prompt token counts and the resumes agree
        if not r["bdone"] or r["finish"] == "error":
            ok = False                               # rust ended every step with BDONE and no error
        if r["finish"] == "stop" and r["calls"][0] != r["calls"][1]:
            ok = False                               # every call of a reply that ended with stop is good
    return ok


def tools_verdict(runs):
    """The verdict of the --tools mode, after its table."""
    print("TOOLS OK" if tools_table(runs) else "TOOLS DIFFER")
    return 0


def daily_verdict(runs):
    """The ending of the --daily mode: the table of --tools without its verdict, then the total tokens and the
    total decode seconds of each engine, then DAILY DONE; no verdict on the texts."""
    tools_table(runs)
    for key, label in (("basalt", "basalt"), ("rust", "basalt-e5")):
        tokens = sum(len(s["tokens"]) for s in runs[key])
        seconds = sum(s["decode_ms"] or 0.0 for s in runs[key]) / 1000.0
        print(f"{label}: {tokens} tokens in {seconds:.1f} s")
    print("DAILY DONE")
    return 0


def run_two_starts(steps, bgens, flags, outdir):
    """The two starts --tools and --daily share: basalt then basalt-e5 with these flags, one run per step with
    the recorded BGEN line of the step; it returns the runs of both, and a Fail goes to the caller."""
    engines = [
        ("basalt", os.path.join(BIN, "basalt"), {}),
        ("rust", os.path.join(BIN, "basalt-e5"),
         {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR}),
    ]
    runs = {}
    for i, (name, binary, env) in enumerate(engines):
        if i > 0:
            wait_card_free(60)                       # the free card between two engines
        for key in ("E5_MODE", "DSH_TOKENIZER_DIR", "E5_DRAFTS"):
            os.environ.pop(key, None)
        for key, value in env.items():
            os.environ[key] = value
        eng = Engine(binary, flags, outdir)
        out = []
        try:
            eng.wait_ready()
            for j, p in enumerate(steps, 1):
                out.append(drive_prompt(eng, name, j, p, recorded_bgen=bgens[p["handle"]]))
        finally:
            eng.shutdown()
            ref, dst = os.path.join(outdir, "ref.err"), os.path.join(outdir, f"{name}.err")
            try:
                os.replace(ref, dst)
            except OSError:
                pass
        runs[name] = out
    return runs


def run_check(steps, bgens, flags, verdict):
    """The check --tools and --daily run the same: the two starts with these flags, the replies decoded and
    their calls counted, texts.md, then the verdict of the mode; a Fail ends it with 1."""
    outdir = os.environ.get("GPU_CHECK_DIR") or os.path.join(REPO, "scratch/e5/talk")
    os.makedirs(outdir, exist_ok=True)
    try:
        runs = run_two_starts(steps, bgens, flags, outdir)
    except Fail as e:
        print(f"e5_talk: {e.reason}", file=sys.stderr)
        return 1
    decode = make_decoder()
    step_tools = [tools_of_bgen(bgens[p["handle"]]) for p in steps]
    texts = {name: [decode(s["tokens"]) for s in runs[name]] for name in ("basalt", "rust")}
    for name in ("basalt", "rust"):
        for s, text in zip(runs[name], texts[name]):
            s["calls"] = count_calls(text, step_tools[s["step"] - 1])
    write_tool_texts(outdir, runs, texts)
    return verdict(runs)


def run_tools(steps, bgens):
    """The --tools mode: two starts with --spec 8 --suffix-draft 0 --grammar on, basalt then basalt-e5, one
    run per step with the recorded BGEN line of the step at max_new 3000, then the verdict and texts.md."""
    model = model_path()
    return run_check(steps, bgens, common_flags(model, 8, 0) + ["--grammar", "on"], tools_verdict)


def run_daily(steps, bgens):
    """The --daily mode: the same check with the daily flags of both starts, then the totals of the engines
    instead of a verdict."""
    model = model_path()
    return run_check(steps, bgens, daily_flags(model), daily_verdict)


def run_tools_mode(steps, dry_run):
    """The --tools mode: with --dry-run it prints the number of tools of each step, else it runs the check."""
    bgens = parse_tools_bgens([s["handle"] for s in steps])
    missing = [s["handle"] for s in steps if s["handle"] not in bgens]
    if missing:
        raise Fail(f"stdin.log carries no BGEN line for handles {missing}")
    if dry_run:
        for i, s in enumerate(steps, 1):
            print(f"step {i}: handle {s['handle']}  n={s['n']}  "
                  f"tools={len(tools_of_bgen(bgens[s['handle']]))}")
        return 0
    return run_tools(steps, bgens)


def run_daily_mode(steps, dry_run):
    """The --daily mode: with --dry-run it prints the two command lines and runs nothing, else it runs."""
    bgens = parse_tools_bgens([s["handle"] for s in steps])
    missing = [s["handle"] for s in steps if s["handle"] not in bgens]
    if missing:
        raise Fail(f"stdin.log carries no BGEN line for handles {missing}")
    if dry_run:
        model = model_path()
        flags = daily_flags(model)
        for name, binary in (("basalt", os.path.join(BIN, "basalt")),
                             ("basalt-e5", os.path.join(BIN, "basalt-e5"))):
            print(f"{name}: {binary} {' '.join(flags)}")
        return 0
    return run_daily(steps, bgens)


def run_conversation(steps, drafts_only):
    outdir = os.environ.get("GPU_CHECK_DIR") or os.path.join(REPO, "scratch/e5/talk")
    os.makedirs(outdir, exist_ok=True)
    model = model_path()
    if drafts_only:
        # The two starts of the fair check, both basalt-e5 with the drafter: the first with E5_DRAFTS=0.
        engines = [
            ("rust8off", os.path.join(BIN, "basalt-e5"), common_flags(model, 8, 0),
             {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR, "E5_DRAFTS": "0"}),
            ("rust8on", os.path.join(BIN, "basalt-e5"), common_flags(model, 8, 0),
             {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR}),
        ]
    else:
        # The four starts, in order: Basalt and basalt-e5 without drafts, then both with the drafter only.
        engines = [
            ("basalt0", os.path.join(BIN, "basalt"), common_flags(model, 0, None), {}),
            ("rust0", os.path.join(BIN, "basalt-e5"), common_flags(model, 0, None),
             {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR}),
            ("basalt8", os.path.join(BIN, "basalt"), common_flags(model, 8, 0), {}),
            ("rust8", os.path.join(BIN, "basalt-e5"), common_flags(model, 8, 0),
             {"E5_MODE": "serve", "DSH_TOKENIZER_DIR": TOK_DIR}),
        ]
    runs = {}
    try:
        for i, (name, binary, flags, env) in enumerate(engines):
            if i > 0:
                wait_card_free(60)                   # the free card between two engines
            # The other starts run in the ambient environment: E5_DRAFTS goes with them.
            for key in ("E5_MODE", "DSH_TOKENIZER_DIR", "E5_DRAFTS"):
                os.environ.pop(key, None)
            runs[name] = run_engine(name, binary, flags, env, steps, outdir)
    except Fail as e:
        print(f"e5_talk: {e.reason}", file=sys.stderr)
        return 1
    with open(os.path.join(outdir, "talk.jsonl"), "w") as w:
        for name, _, _, _ in engines:
            for s in runs[name]:
                w.write(json.dumps({"engine": name, **s}) + "\n")
    if drafts_only:
        return drafts_verdict(runs)
    names = ("basalt0", "rust0", "basalt8", "rust8")
    ok = True
    for i in range(len(runs["basalt0"])):
        n = " ".join(str(runs[k][i]["n"]) for k in names)
        resumed = " ".join(str(runs[k][i]["resumed"]) for k in names)
        tok_s = " ".join(fmt(runs[k][i]["tok_s"]) for k in names)
        drafts = "  ".join(f"{k} {fmt(runs[k][i]['acc'])}/{fmt(runs[k][i]['off'])}/{fmt(runs[k][i]['win'])}"
                           for k in ("basalt8", "rust8"))
        eq00 = common_prefix(runs["rust0"][i]["tokens"], runs["basalt0"][i]["tokens"], MAX_NEW)
        eq80 = common_prefix(runs["rust8"][i]["tokens"], runs["rust0"][i]["tokens"], MAX_NEW)
        eq88 = common_prefix(runs["rust8"][i]["tokens"], runs["basalt8"][i]["tokens"], MAX_NEW)
        print(f"step {i + 1}: n {n}  resumed {resumed}  tok_s {tok_s}  drafts {drafts}  "
              f"equal rust0/basalt0 {eq00}  rust8/rust0 {eq80}  rust8/basalt8 {eq88}")
        for k in names:
            if runs[k][i]["n"] != runs["basalt0"][i]["n"] or runs[k][i]["resumed"] != runs["basalt0"][i]["resumed"]:
                ok = False
        for k in ("rust0", "rust8"):
            if not runs[k][i]["bdone"]:
                ok = False
        # The rust 8 vs rust 0 count is information only: the two starts hold different experts on the card.
    print("TALK OK" if ok else "TALK DIFFERS")
    return 0


def main(argv):
    ap = argparse.ArgumentParser(prog="e5_talk.py",
                                 description="One real conversation through Basalt and basalt-e5.")
    ap.add_argument("--dry-run", action="store_true",
                    help="parse the recording only and print the steps with their token counts and sizes")
    ap.add_argument("--drafts-only", action="store_true",
                    help="run the fair drafts check: two basalt-e5 starts, E5_DRAFTS=0 then without it")
    ap.add_argument("--sampled", action="store_true",
                    help="run the sampling check: basalt once per step, rust three times (no seed, seed 7 twice)")
    ap.add_argument("--tools", action="store_true",
                    help="run the tool-grammar check: basalt against basalt-e5, both with --grammar on")
    ap.add_argument("--daily", action="store_true",
                    help="run the daily speed check: the --tools check with the daily flags of both starts")
    args = ap.parse_args(argv)
    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)
    try:
        steps = load_prompts()
    except Fail as e:
        print(f"e5_talk: {e.reason}", file=sys.stderr)
        return 1
    if args.tools:
        try:
            return run_tools_mode(steps, args.dry_run)
        except Fail as e:
            print(f"e5_talk: {e.reason}", file=sys.stderr)
            return 1
    if args.daily:
        try:
            return run_daily_mode(steps, args.dry_run)
        except Fail as e:
            print(f"e5_talk: {e.reason}", file=sys.stderr)
            return 1
    if args.dry_run:
        for i, s in enumerate(steps, 1):
            print(f"step {i}: handle {s['handle']}  n={s['n']}  body={len(s['body'])} bytes")
        return 0
    if args.sampled:
        return run_sampled(steps)
    return run_conversation(steps, args.drafts_only)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))