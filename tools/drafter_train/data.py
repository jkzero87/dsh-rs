"""The CPU-only parts of the drafter trainer: loop detection in the text and
checkpoint save/load for stopping and resuming. Nothing here touches CUDA;
test_data.py tests it on the CPU. train.py imports from this file."""

import json
import os
from pathlib import Path

import numpy as np
import torch

MIN_LOOP = 1000  # Tokens a span needs to have to be a loop at all.
GRAM = 16  # The n-gram size a span's repetition is measured with.


def is_loop(ids, min_len=MIN_LOOP, gram=GRAM):
    """True when `ids` is a span of at least `min_len` tokens whose `gram`-grams
    are mostly repeats: fewer distinct ones than half of all of them."""
    n = len(ids)
    if n < min_len:
        return False
    total = n - gram + 1
    if total <= 0:
        return False
    seen = set()
    add = seen.add
    for i in range(total):
        add(tuple(ids[i : i + gram]))
        if 2 * len(seen) >= total:
            return False  # Distinct grams have reached half; not a loop.
    return True


def load_rows(directory):
    """Read one features directory on the CPU: the index rows, the spans that
    are loops dropped, and the anchors and ends the trainer's blocks need. A
    span is dropped when its tokens are a loop (see is_loop); the remaining
    spans of at least two tokens build the anchors, as before.

    Returns (rows, stats). Each kept row has keys file, session, kind, ids,
    spans (the kept ones), anchors and ends; stats counts the spans and tokens
    dropped as loops and the spans and tokens kept."""
    directory = Path(directory)
    rows = [json.loads(line) for line in open(directory / "index.jsonl")]
    stats = {
        "dropped_spans": 0,
        "dropped_tokens": 0,
        "kept_spans": 0,
        "kept_tokens": 0,
    }
    kept_rows = []
    for row in rows:
        ids = row["ids"]
        kept_spans = []
        for start, end in row["spans"]:
            if is_loop(ids[start:end]):
                stats["dropped_spans"] += 1
                stats["dropped_tokens"] += end - start
            elif end - start >= 2:
                kept_spans.append((start, end))
        row["spans"] = kept_spans
        # Anchors: a block's pending token and the token after it are the
        # target's.
        row["anchors"] = np.concatenate(
            [np.arange(start, end - 1) for start, end in kept_spans]
            or [np.zeros(0, int)]
        )
        row["ends"] = np.concatenate(
            [np.full(end - 1 - start, end) for start, end in kept_spans]
            or [np.zeros(0, int)]
        )
        stats["kept_spans"] += len(kept_spans)
        stats["kept_tokens"] += sum(end - start for start, end in kept_spans)
        if len(row["anchors"]):
            kept_rows.append(row)
    return kept_rows, stats


def pace_weights(q, real, alpha):
    """The D-PACE weights (arXiv 2605.18810) of one block of rows.

    `q` is [blocks, 7], the draft's probability of the recorded token at each
    row; `real` is the bool mask of the same shape. With s = alpha +
    (1 - alpha) * q where real and 0 elsewhere, c the cumulative product of s
    along the rows, the weight of row j is the sum of c over the rows j, j+1,
    ... to the last. Detached from the gradient, in float32."""
    q = q.detach().float()
    s = torch.where(real, alpha + (1.0 - alpha) * q, torch.zeros_like(q))
    c = torch.cumprod(s, dim=1)
    return c.flip(1).cumsum(dim=1).flip(1)


def save_state(path, step, named_params, optimizer, ema=None, best=0.0, rng=None):
    """Write a resumable checkpoint to `path`: `step`, every parameter by name
    in fp32, the optimizer state, the EMA weights when there are any, `best`,
    the state of `rng`, and the torch CPU and CUDA random states. Writes to
    `path` + ".tmp" and renames, so a kill mid-write leaves the last whole
    checkpoint in place."""
    payload = {
        "step": step,
        "params": {
            name: p.detach().to("cpu", torch.float32) for name, p in named_params
        },
        "optimizer": optimizer.state_dict(),
        "ema": (
            [e.detach().to("cpu", torch.float32) for e in ema]
            if ema is not None
            else None
        ),
        "best": best,
        "rng": rng.getstate() if rng is not None else None,
        "torch_cpu": torch.get_rng_state(),
        "torch_cuda": torch.cuda.get_rng_state() if torch.cuda.is_available() else None,
    }
    tmp = Path(str(path) + ".tmp")
    torch.save(payload, tmp)
    os.replace(tmp, path)


def load_state(path):
    """Read back what save_state wrote, as CPU tensors."""
    return torch.load(path, map_location="cpu", weights_only=False)