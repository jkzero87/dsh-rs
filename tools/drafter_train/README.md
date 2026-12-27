# drafter_train: the published DFlash2 trainer, for our own draft model

`drafter.py`, `train.py` and `delta.py` are copied from
<https://github.com/mupt-ai/dari-inference>, folder `training/qwen4_dflash`,
at commit `f671b80351ba60c2eb48c4237fc40f65cbd6dabf` (main, 2026-12-21; the
last commit that touched the folder is
`44b1e510a6a71ec5951779615b6c35934ad56421`, 2026-12-10). The repository is
Apache-2.0; its `LICENSE` is here next to them. The folder also holds
`capture.py`, `generate.py` and a README upstream; we did not copy those.

Upstream runs them as `python -m training.qwen4_dflash.train` from the
repository root, and ships no `__init__.py`. Here they run from this repo:

    python -m tools.drafter_train.train DRAFT TARGET FEATURES OUT ...

with empty `__init__.py` files added at `tools/` and `tools/drafter_train/`
so the relative import of `drafter` resolves.

What we changed:

* `train.py`: each log row (stdout and `log.jsonl`) also carries `"gib"`,
  `torch.cuda.max_memory_allocated()` in GiB, and `"s_step"`, the seconds per
  step since the last row (for the first row, since the start). The row now
  comes every `--log-every` steps (default 20), not every 20.
* `train.py`: within a kind, a sequence is drawn in proportion to its number
  of anchors, times `--greedy-weight` where that applies; before, every
  sequence of a kind had the same chance.
* `train.py` and new `data.py`: loop spans are dropped. `is_loop(ids)` is
  true for a span of at least 1,000 tokens whose distinct 16-grams are less
  than half of all its 16-grams; the loading drops those spans before it
  makes anchors and ends, and prints for train and held the spans and tokens
  dropped and the spans and tokens kept.
* `train.py` and `data.py`: stop and resume. `OUT/state.pt` holds the step,
  the fp32 parameters by name, the optimizer state, the EMA weights if any,
  the best held mean, and the states of the sampler and the torch CPU and
  CUDA random numbers. It is written to `state.pt.tmp` and renamed, every
  `--save-every` steps (default 50) and at the end. A start that finds one
  prints `resumed at step N` and goes on from step `N + 1` without the step 0
  measure; the rate schedule keeps depending only on the step and `--steps`.
  SIGINT and SIGTERM finish the current step, save, print `stopped at step N,
  state saved` and exit 0. `--stop-at N` ends after step N as if it were the
  last one (measure and save) while the schedule still runs over `--steps`.
  `torch.cuda.empty_cache()` runs before every measure.
* `train.py` and `data.py`: `--pace ALPHA` (a float, default 0 = off) weighs
  each row by the D-PACE weights (arXiv 2605.18810): `pace_weights(q, real,
  alpha)` in data.py, with q the draft's probability of the recorded token
  under unary; the weights replace `weights * real` in the loss, the same
  ones for the token and the selector losses, and the division by their sum
  stays. The measure on held text does not change.
* `data.py` holds what can be tested without a GPU; new `test_data.py`
  asserts `is_loop` on a repeated 40-token block, on random ids and on a
  short repeated span, and that a state written and read back is equal, with
  a small fake model and AdamW, and the next optimizer step gives the same
  parameters as without the save.
* `drafter.py` and `delta.py`: byte-identical copies.