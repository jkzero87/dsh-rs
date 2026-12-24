"""CPU tests for tools/drafter_train/data.py, plain Python with asserts:

    CUDA_VISIBLE_DEVICES="" ~/es-reasoning-finetune/.venv-train/bin/python \
        tools/drafter_train/test_data.py

is_loop on a repeated 40-token block (true), on random ids (false), on a
short repeated span (false); a state written and read back is equal, with a
small fake model and AdamW, and the next optimizer step gives the same
parameters as without the save.
"""

import random
import sys
import tempfile
from pathlib import Path

import torch
import torch.nn as nn

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO))

from tools.drafter_train.data import is_loop, load_state, save_state  # noqa: E402

# ---- is_loop ------------------------------------------------------------------

pick = random.Random(0)
block = [pick.randrange(50000) for _ in range(40)]

repeated = block * 25  # 1000 tokens of a repeated 40-token block
assert is_loop(repeated) is True

random_ids = [pick.randrange(50000) for _ in range(2000)]
assert is_loop(random_ids) is False

short = block * 10  # 400 tokens: repeated, but under 1,000
assert is_loop(short) is False

# ---- state written and read back ----------------------------------------------


class Tiny(nn.Module):
    def __init__(self):
        super().__init__()
        self.fc1 = nn.Linear(16, 32)
        self.fc2 = nn.Linear(32, 8)

    def forward(self, x):
        return self.fc2(torch.relu(self.fc1(x)))


def run_steps(model, opt, n):
    """n optimizer steps; the random draws make the torch RNG state matter."""
    for _ in range(n):
        x = torch.randn(5, 16)
        loss = model(x).pow(2).mean()
        opt.zero_grad(set_to_none=True)
        loss.backward()
        opt.step()


torch.manual_seed(1234)
model = Tiny()
opt = torch.optim.AdamW(model.parameters(), lr=1e-3, weight_decay=0.01)
run_steps(model, opt, 3)

ema = [p.detach().clone() for p in model.parameters()]
rng = random.Random(7)
rng.random()
rng.randrange(100)
best = 0.5678
step = 3

SCRATCH = REPO / "scratch"
SCRATCH.mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=SCRATCH) as tmpdir:
    path = Path(tmpdir) / "state.pt"
    save_state(path, step, model.named_parameters(), opt, ema=ema, best=best, rng=rng)
    assert path.exists()
    assert not Path(str(path) + ".tmp").exists()  # written and renamed

    state = load_state(path)
    assert state["step"] == step
    assert state["best"] == best
    assert state["torch_cuda"] is None  # CPU only here
    for name, p in model.named_parameters():
        saved = state["params"][name]
        assert saved.dtype == torch.float32
        assert torch.equal(saved, p.detach())
    for e, p in zip(state["ema"], model.parameters()):
        assert torch.equal(e, p.detach())
    assert state["rng"] == rng.getstate()
    assert torch.equal(state["torch_cpu"], torch.get_rng_state())

    # Without any save: one more step on the model as it is.
    run_steps(model, opt, 1)
    reference = {name: p.detach().clone() for name, p in model.named_parameters()}

    # With the save: a fresh model and optimizer, the state loaded back.
    torch.manual_seed(1234)
    model2 = Tiny()
    opt2 = torch.optim.AdamW(model2.parameters(), lr=1e-3, weight_decay=0.01)
    for name, p in model2.named_parameters():
        p.data.copy_(state["params"][name])
    opt2.load_state_dict(state["optimizer"])
    torch.set_rng_state(state["torch_cpu"])
    rng2 = random.Random()
    rng2.setstate(state["rng"])
    assert rng2.getstate() == rng.getstate()

    run_steps(model2, opt2, 1)
    for name, p in model2.named_parameters():
        assert torch.equal(p.detach(), reference[name]), name

print("test_data: all asserts passed")