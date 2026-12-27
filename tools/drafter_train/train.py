"""Train a Qwen4 draft model on the target's own text.

    python -m training.qwen4_dflash.train DRAFT TARGET FEATURES OUT
        [--held FEATURES] [--steps N] [--rate R] [--mix agent=4,code=2,...]

DRAFT is the draft model to start from (`RadixArk/Qwen4-35B-A3B-Dflash2`,
Apache-2.0), TARGET the bf16 target checkpoint, whose embedding and
vocabulary head the draft shares, FEATURES one or more comma-separated
directories written by `capture.py`.

A step draws windows of sequences and, in each, anchors where the target
was writing. A block at an anchor sees the features before it and predicts
the seven tokens after it. The loss is SpecForge's DFlash 2 objective: cross
entropy of each row's token (optionally blended with teacher top-k KL), later
rows weighing exp(-(k - 1) / gamma), plus the selector's cross entropy over
each row's top candidates where the token is among them, given the true token
before.

`--held` features are never trained on: every `--every` steps the tokens a
round would yield on them are printed for each kind of text (greedy, the
selector's path, all seven drafts verified), and the best checkpoint by
their full-set mean is kept in OUT.

`--pace ALPHA` (a float, 0 = off) weighs each row by the D-PACE weights
(arXiv 2605.18810): `pace_weights` in data.py, with q the draft's
probability of the recorded token under unary. The weights replace
`weights * real` in the loss, the same ones for the token and the selector
loss, and the division by their sum stays. The measure on held text does
not change.

OUT/state.pt holds everything needed to stop and resume: the step, the fp32
parameters by name, the optimizer state, the EMA weights when there are any,
the best held mean, and the states of the sampler and the torch CPU and CUDA
random numbers. It is written every `--save-every` steps and at the end; a
start that finds one continues after its step without the step 0 measure.
SIGINT and SIGTERM finish the current step, save, and exit 0. `--stop-at N`
ends after step N as if it were the last one, while the rate schedule still
runs over `--steps`.
"""

import argparse
import json
import math
import random
import signal
import sys
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn.functional as F
from safetensors import safe_open

from .drafter import Drafter
from .data import load_rows, load_state, pace_weights, save_state

parser = argparse.ArgumentParser()
parser.add_argument("draft", type=Path)
parser.add_argument("target", type=Path)
parser.add_argument(
    "features", help="one or more comma-separated capture feature directories"
)
parser.add_argument("out", type=Path)
parser.add_argument("--held", type=Path)
parser.add_argument("--steps", type=int, default=6000)
parser.add_argument("--rate", type=float, default=1e-4)
parser.add_argument("--min-rate", type=float, default=0.0, help="cosine floor ratio")
parser.add_argument("--warm", type=int, default=200)
parser.add_argument("--windows", type=int, default=8, help="windows a step")
parser.add_argument("--anchors", type=int, default=256, help="blocks a window")
parser.add_argument(
    "--span", type=int, default=4096, help="positions a window holds at most"
)
parser.add_argument("--gamma", type=float, default=7.0)
parser.add_argument("--sel-weight", type=float, default=1.0)
parser.add_argument(
    "--pace",
    type=float,
    default=0.0,
    help="D-PACE weight alpha (arXiv 2605.18810; 0 = off)",
)
parser.add_argument("--mix", default="agent=4,calls=1,code=2,edit=1.5,chat=1.5")
parser.add_argument(
    "--greedy-weight",
    type=float,
    default=1.0,
    help="relative sampling weight for greedy=True sequences",
)
parser.add_argument(
    "--sp",
    type=float,
    default=0.0,
    help="decoupled L2-SP anchor regularization toward initial checkpoint weights",
)
parser.add_argument(
    "--weight-decay", type=float, default=0.0, help="AdamW weight decay"
)
parser.add_argument(
    "--ema", type=float, default=0.0, help="EMA decay (e.g. 0.995; 0 disables)"
)
parser.add_argument(
    "--kl",
    type=float,
    default=0.0,
    help="blend weight on teacher top-k KL (0 = hard CE only, 1 = pure KL)",
)
parser.add_argument(
    "--kl-temp", type=float, default=1.0, help="temperature on teacher top-k logits"
)
parser.add_argument(
    "--kl-sel",
    type=float,
    default=0.0,
    help="blend weight on teacher distribution for selector candidates",
)
parser.add_argument(
    "--unfreeze-fc",
    action="store_true",
    help="train fc.weight and hidden_norm.weight from raw 5-tap features",
)
parser.add_argument(
    "--fc-rate",
    type=float,
    default=None,
    help="separate peak LR for fc.weight and hidden_norm.weight when unfrozen",
)
parser.add_argument("--bf16", action="store_true", help="bf16 autocast forward")
parser.add_argument(
    "--compile", action="store_true", help="torch.compile(model.forward, dynamic=True)"
)
parser.add_argument("--every", type=int, default=500)
parser.add_argument("--log-every", type=int, default=20)
parser.add_argument("--seed", type=int, default=0)
parser.add_argument(
    "--save-every", type=int, default=50, help="steps between state.pt saves"
)
parser.add_argument(
    "--stop-at",
    type=int,
    default=None,
    help="end after this step as if it were the last one",
)
args = parser.parse_args()
print(f"pace {args.pace}", flush=True)
torch.manual_seed(args.seed)
rng = random.Random(args.seed)
torch.backends.cuda.matmul.allow_tf32 = True

# SIGINT and SIGTERM ask the loop to end: it finishes the current step, saves
# the state, prints where it stopped, and exits 0.
STOP_REQUESTED = False


def _request_stop(signum, frame):
    global STOP_REQUESTED
    STOP_REQUESTED = True


signal.signal(signal.SIGINT, _request_stop)
signal.signal(signal.SIGTERM, _request_stop)


def tensor(snapshot, name):
    """One tensor of a sharded checkpoint."""
    index = json.loads((snapshot / "model.safetensors.index.json").read_text())[
        "weight_map"
    ]
    with safe_open(str(snapshot / index[name]), "pt") as shard:
        return shard.get_tensor(name)


embed = tensor(args.target, "model.language_model.embed_tokens.weight").cuda()
head = tensor(args.target, "lm_head.weight").cuda()
model = Drafter(args.draft, embed, head, unfreeze_fc=args.unfreeze_fc).cuda()
fwd = torch.compile(model.forward, dynamic=True) if args.compile else model.forward
B = model.block
weights = torch.exp(
    -torch.arange(B - 1, device="cuda") / args.gamma
)  # By row after the anchor.


def load_one(directory, require_raw=False):
    """One features directory, as kept rows plus the span counts. The loop
    spans are already dropped and the anchors built: see data.load_rows."""
    directory = Path(directory)
    rows, stats = load_rows(directory)
    kept = []
    for row in rows:
        row["path"] = directory / row["file"]
        raw_path = directory / ("raw-" + row["file"])
        fp8_path = directory / ("fp8-" + row["file"])
        if raw_path.exists():
            row["raw_path"] = raw_path
            row["raw_fp8"] = False
        elif fp8_path.exists():
            row["raw_path"] = fp8_path
            row["raw_fp8"] = True
        else:
            row["raw_path"] = None
            row["raw_fp8"] = False
        if require_raw and row["raw_path"] is None:
            continue
        topk_path = directory / ("topk-" + Path(row["file"]).stem + ".npz")
        row["topk_path"] = topk_path if topk_path.exists() else None
        kept.append(row)
    return kept, stats


def load(spec, require_raw=False):
    """One or more comma-separated directories, as kept rows plus the span
    counts of all of them."""
    rows = []
    stats = {
        "dropped_spans": 0,
        "dropped_tokens": 0,
        "kept_spans": 0,
        "kept_tokens": 0,
    }
    for part in str(spec).split(","):
        part = part.strip()
        if part:
            part_rows, part_stats = load_one(part, require_raw=require_raw)
            rows.extend(part_rows)
            for key in stats:
                stats[key] += part_stats[key]
    return rows, stats


def stats_line(name, stats):
    return (
        f"{name}: spans dropped {stats['dropped_spans']}, "
        f"tokens dropped {stats['dropped_tokens']}, "
        f"spans kept {stats['kept_spans']}, "
        f"tokens kept {stats['kept_tokens']}"
    )


def load_context(row, first, stop, use_raw):
    if use_raw:
        arr = np.load(row["raw_path"], mmap_mode="r")[first:stop]
        if row["raw_fp8"]:
            t = torch.from_numpy(np.array(arr, copy=True)).cuda()
            return t.view(torch.float8_e4m3fn).float()
        return torch.from_numpy(arr.astype(np.float32)).cuda()
    arr = np.load(row["path"], mmap_mode="r")[first:stop]
    if arr.dtype == np.uint8:
        t = torch.from_numpy(np.array(arr, copy=True)).cuda()
        return t.view(torch.float8_e4m3fn).float()
    return torch.from_numpy(arr.astype(np.float32)).cuda()


def blocks(row, count, pick, use_raw=False, load_topk=False):
    """A window of a sequence and up to `count` anchors in it."""
    ids, anchors, ends = row["ids"], row["anchors"], row["ends"]
    first = 0
    if len(ids) > args.span:
        # A window that ends somewhere the target was writing.
        last = int(anchors[pick.randrange(len(anchors))]) + B
        first = max(min(last, len(ids)) - args.span, 0)
    stop = first + args.span
    # An anchor has the window's history behind it, or the sequence's start.
    usable = (
        (anchors + B <= stop)
        & ((anchors >= first + model.window // 2) | (first == 0))
        & (anchors >= 1)
    )
    anchors, ends = anchors[usable], ends[usable]
    if not len(anchors):
        return None
    if len(anchors) > count:
        chosen = np.sort(np.array(pick.sample(range(len(anchors)), count)))
        anchors, ends = anchors[chosen], ends[chosen]
    context = load_context(row, first, stop, use_raw)
    tokens = np.array(ids + [0] * B)
    after = anchors[:, None] + np.arange(1, B)
    real = after < ends[:, None]
    topk = None
    if load_topk and row["topk_path"] is not None:
        z = np.load(row["topk_path"])
        pos = z["pos"]  # sorted int32 [M]; pos p predicts token p+1
        query = (anchors[:, None] + np.arange(B - 1)).ravel()
        idx = np.searchsorted(pos, query)
        valid = (idx < len(pos)) & (pos[np.minimum(idx, max(len(pos) - 1, 0))] == query)
        idx = np.minimum(idx, max(len(pos) - 1, 0))
        t_ids = z["ids"][idx].reshape(len(anchors), B - 1, -1)
        t_logits = z["logits"][idx].reshape(len(anchors), B - 1, -1)
        t_valid = valid.reshape(len(anchors), B - 1) & real
        topk = (
            torch.from_numpy(t_ids.astype(np.int64)).cuda(),
            torch.from_numpy(t_logits.astype(np.float32)).cuda(),
            torch.from_numpy(t_valid).cuda(),
        )
    return (
        context,
        first,
        torch.from_numpy(anchors).cuda(),
        torch.from_numpy(tokens[anchors]).cuda(),
        torch.from_numpy(tokens[after]).cuda(),
        torch.from_numpy(real).cuda(),
        use_raw,
        topk,
    )


def forward(batch, eval_mode=False):
    """(loss, drafts kept per block when all seven are verified)."""
    context, first, anchors, tokens, labels, real, use_raw, topk = batch
    if args.bf16:
        with torch.autocast("cuda", dtype=torch.bfloat16):
            rows = (model.forward if eval_mode else fwd)(
                context, first, tokens, anchors, raw=use_raw
            )[:, 1:]
            unary = model.logits(rows)
        rows = rows.float()
        unary = unary.float()
    else:
        rows = (model.forward if eval_mode else fwd)(
            context, first, tokens, anchors, raw=use_raw
        )[:, 1:]
        with torch.autocast("cuda", dtype=torch.bfloat16):
            unary = model.logits(rows)
    if args.pace > 0.0:
        q = torch.exp(
            F.log_softmax(unary, dim=-1).gather(-1, labels[..., None]).squeeze(-1)
        )
        weight = pace_weights(q, real, args.pace)
    else:
        weight = weights * real
    token = F.cross_entropy(
        unary.flatten(0, 1), labels.flatten(), reduction="none"
    ).view_as(labels)
    if topk is not None and args.kl > 0.0:
        t_ids, t_logits, t_valid = topk
        lse = torch.logsumexp(unary, dim=-1, keepdim=True)
        gathered = unary.gather(-1, t_ids) - lse
        q = F.softmax(t_logits / args.kl_temp, dim=-1)
        kl_tok = -(q * gathered).sum(dim=-1)
        token = torch.where(
            t_valid, (1.0 - args.kl) * token + args.kl * kl_tok, token
        )
    values, ids = unary.topk(model.candidates, dim=-1)
    before = torch.cat([tokens[:, None], labels[:, :-1]], dim=1)
    scores = model.select(rows, values, ids, before)
    covered = ids == labels[..., None]
    chosen = F.cross_entropy(
        scores.flatten(0, 1), covered.long().argmax(-1).flatten(), reduction="none"
    ).view_as(labels) * covered.any(-1)
    if topk is not None and args.kl_sel > 0.0:
        t_ids, t_logits, t_valid = topk
        # Match selector candidate ids against teacher top-k ids.
        match = ids[..., None] == t_ids[..., None, :]  # [A, 7, k, K]
        q_full = F.softmax(t_logits / args.kl_temp, dim=-1)  # [A, 7, K]
        q_cand = (match.float() * q_full[..., None, :]).sum(dim=-1)  # [A, 7, k]
        mass = q_cand.sum(dim=-1, keepdim=True)  # [A, 7, 1]
        has_mass = (mass.squeeze(-1) > 1e-4) & t_valid
        q_norm = q_cand / mass.clamp(min=1e-6)
        log_ps = F.log_softmax(scores, dim=-1)
        kl_sel = -(q_norm * log_ps).sum(dim=-1)
        chosen = torch.where(
            has_mass, (1.0 - args.kl_sel) * chosen + args.kl_sel * kl_sel, chosen
        )
    loss = ((token + args.sel_weight * chosen) * weight).sum() / weight.sum()
    with torch.no_grad():
        right = (
            ids.gather(-1, scores.argmax(-1, keepdim=True)).squeeze(-1) == labels
        ) & real
        kept = right.long().cumprod(dim=1).sum(dim=1).float()
    return loss, kept


@torch.no_grad()
def measure(rows, most=4000, use_raw=False):
    """Tokens a round yields on held text, by kind: one plus the drafts kept."""
    torch.cuda.empty_cache()
    model.eval()
    pick = random.Random(1)
    kept = {}
    for row in rows:
        seen = kept.setdefault(row["kind"], [])
        if (not most or sum(len(k) for k in seen) < most) and (
            batch := blocks(row, 128, pick, use_raw=use_raw, load_topk=False)
        ):
            seen.append(forward(batch, eval_mode=True)[1].cpu())
    model.train()
    return {
        kind: round(1 + float(torch.cat(values).mean()), 3)
        for kind, values in sorted(kept.items())
    }


train, train_stats = load(args.features, require_raw=args.unfreeze_fc)
held, held_stats = (
    load(args.held, require_raw=args.unfreeze_fc) if args.held else ([], None)
)
print(stats_line("train", train_stats), flush=True)
if held_stats:
    print(stats_line("held", held_stats), flush=True)
mix = {
    kind: float(share)
    for kind, share in (part.split("=") for part in args.mix.split(","))
}
kinds = {kind: [row for row in train if row["kind"] == kind] for kind in mix}
kinds = {kind: rows for kind, rows in kinds.items() if rows}
# Within a kind, a sequence is drawn in proportion to its number of anchors,
# times greedy_weight where that applies.
kind_weights = {
    kind: [
        len(row["anchors"]) * (args.greedy_weight if row.get("greedy") else 1.0)
        for row in rows
    ]
    for kind, rows in kinds.items()
}
n_topk = sum(1 for r in train if r["topk_path"] is not None)
print(
    {kind: len(rows) for kind, rows in kinds.items()},
    "held",
    len(held),
    "topk",
    n_topk,
    flush=True,
)

fc_names = set(Drafter.FROZEN)
fc_params, main_params = [], []
for name in model.names:
    p = model.w(name)
    if not p.requires_grad:
        continue
    if name in fc_names:
        fc_params.append(p)
    else:
        main_params.append(p)
trained = main_params + fc_params
groups = [{"params": main_params, "lr": args.rate, "base_lr": args.rate}]
if fc_params:
    fc_lr = args.fc_rate if args.fc_rate is not None else args.rate
    groups.append({"params": fc_params, "lr": fc_lr, "base_lr": fc_lr})
optimizer = torch.optim.AdamW(
    groups, betas=(0.9, 0.95), weight_decay=args.weight_decay
)

# Snapshot initial weights for L2-SP anchor regularization.
anchor_weights = (
    {p: p.detach().clone() for p in trained} if args.sp > 0.0 else None
)
ema_weights = (
    [p.detach().clone() for p in trained] if args.ema > 0.0 else None
)


def swap_ema():
    for p, e in zip(trained, ema_weights):
        tmp = p.data.clone()
        p.data.copy_(e)
        e.copy_(tmp)


args.out.mkdir(parents=True, exist_ok=True)
log = open(args.out / "log.jsonl", "a")
STATE = args.out / "state.pt"
best = 0.0
start_step = 1
if STATE.exists():
    # Continue where the last run stopped: parameters, optimizer, EMA, best,
    # and every random state, then the step after the saved one.
    state = load_state(STATE)
    for name in model.names:
        model.w(name).data.copy_(state["params"][name])
    optimizer.load_state_dict(state["optimizer"])
    if state["ema"] is not None:
        ema_weights = [e.cuda() for e in state["ema"]]
    best = state["best"]
    rng.setstate(state["rng"])
    torch.set_rng_state(state["torch_cpu"])
    if state["torch_cuda"] is not None:
        torch.cuda.set_rng_state(state["torch_cuda"])
    start_step = state["step"] + 1
    print(f"resumed at step {state['step']}", flush=True)


def save_checkpoint(step, best):
    """Write state.pt: everything needed to continue after `step`."""
    save_state(
        STATE,
        step,
        [(name, model.w(name)) for name in model.names],
        optimizer,
        ema=ema_weights,
        best=best,
        rng=rng,
    )


if held and start_step == 1:
    gate = measure(held, most=4000, use_raw=args.unfreeze_fc)
    full = measure(held, most=0, use_raw=args.unfreeze_fc)
    best = sum(full.values()) / len(full)
    print(
        f"step 0 held_gate {gate} (mean {sum(gate.values())/len(gate):.3f}) | "
        f"held_full {full} (mean {best:.3f})",
        flush=True,
    )
    log.write(json.dumps({"step": 0, "held": gate, "held_full": full}) + "\n")
    log.flush()

began, lost, kept = time.time(), 0.0, []
last_log_time, last_log_step = began, 0  # for "s_step": the seconds per step since the last row
last_saved = 0
for step in range(start_step, args.steps + 1):
    # The rate schedule depends only on the step and --steps, also after a resume.
    cos = 0.5 + 0.5 * math.cos(math.pi * step / args.steps)
    mult = min(step / max(args.warm, 1), 1.0) * (
        args.min_rate + (1.0 - args.min_rate) * cos
    )
    for group in optimizer.param_groups:
        group["lr"] = group["base_lr"] * mult
    rate = optimizer.param_groups[0]["lr"]
    optimizer.zero_grad(set_to_none=True)
    done = 0
    while done < args.windows:
        kind = rng.choices(list(kinds), [mix[k] for k in kinds])[0]
        row = rng.choices(kinds[kind], weights=kind_weights[kind], k=1)[0]
        batch = blocks(
            row,
            args.anchors,
            rng,
            use_raw=args.unfreeze_fc,
            load_topk=(args.kl > 0.0 or args.kl_sel > 0.0),
        )
        if batch is None:
            continue
        loss, yielded = forward(batch)
        (loss / args.windows).backward()
        lost += loss.detach().item() / args.windows
        kept.append(yielded.mean().item())
        done += 1
    torch.nn.utils.clip_grad_norm_(trained, 1.0)
    optimizer.step()
    if anchor_weights is not None:
        with torch.no_grad():
            for group in optimizer.param_groups:
                for p in group["params"]:
                    p.data.add_(anchor_weights[p] - p.data, alpha=group["lr"] * args.sp)
    if ema_weights is not None:
        with torch.no_grad():
            decay = min(args.ema, (1 + step) / (10 + step))
            for p, e in zip(trained, ema_weights):
                e.mul_(decay).add_(p.data, alpha=1.0 - decay)
    if step % args.log_every == 0:
        now = time.time()
        row = {
            "step": step,
            "loss": round(lost / args.log_every, 4),
            "tokens": round(1 + sum(kept) / len(kept), 3),
            "rate": rate,
            "s": round(now - began),
            # added by us: peak GPU memory so far, and the seconds per step since the last row
            "gib": round(torch.cuda.max_memory_allocated() / 1024**3, 3),
            "s_step": round((now - last_log_time) / (step - last_log_step), 3),
        }
        print(row, flush=True)
        log.write(json.dumps(row) + "\n")
        log.flush()
        lost, kept = 0.0, []
        last_log_time, last_log_step = now, step
    if (
        step % args.every == 0
        or step == args.steps
        or (args.stop_at is not None and step == args.stop_at)
    ):
        model.save(args.out / "last")
        if held:
            gate = measure(held, most=4000, use_raw=args.unfreeze_fc)
            full = measure(held, most=0, use_raw=args.unfreeze_fc)
            mean = sum(full.values()) / len(full)
            print(
                f"step {step} held_gate {gate} (mean {sum(gate.values())/len(gate):.3f}) | "
                f"held_full {full} (mean {mean:.3f})",
                flush=True,
            )
            entry = {"step": step, "held": gate, "held_full": full}
            if mean > best:
                best = mean
                model.save(args.out / "best")
            if ema_weights is not None:
                swap_ema()
                egate = measure(held, most=4000, use_raw=args.unfreeze_fc)
                efull = measure(held, most=0, use_raw=args.unfreeze_fc)
                emean = sum(efull.values()) / len(efull)
                print(
                    f"step {step} EMA_gate {egate} (mean {sum(egate.values())/len(egate):.3f}) | "
                    f"EMA_full {efull} (mean {emean:.3f})",
                    flush=True,
                )
                entry["ema_held"] = egate
                entry["ema_held_full"] = efull
                if emean > best:
                    best = emean
                    model.save(args.out / "best")
                swap_ema()
            log.write(json.dumps(entry) + "\n")
            log.flush()
    if step % args.save_every == 0:
        save_checkpoint(step, best)
        last_saved = step
    if args.stop_at is not None and step >= args.stop_at:
        # End the run the way its last step would have ended.
        if last_saved != step:
            save_checkpoint(step, best)
        break
    if STOP_REQUESTED:
        # A signal asked to end: the step above is finished, save and go.
        save_checkpoint(step, best)
        print(f"stopped at step {step}, state saved", flush=True)
        sys.exit(0)
else:
    # The loop ran to --steps: state.pt saved at the end too.
    if start_step <= args.steps and last_saved != args.steps:
        save_checkpoint(args.steps, best)
