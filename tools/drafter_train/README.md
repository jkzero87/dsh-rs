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

* `train.py`: each 20-step log row (stdout and `log.jsonl`) also carries
  `"gib"`, `torch.cuda.max_memory_allocated()` in GiB, and `"s_step"`, the
  seconds per step since the last row (for the first row, since the start).
  Nothing else in the file changed.
* `drafter.py` and `delta.py`: byte-identical copies.