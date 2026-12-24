"""A DFlash 2 draft model in PyTorch, for training: the layout and tensor
names of `RadixArk/Qwen4-35B-A3B-Dflash2`, which `engines/qwen4/dflash.py`
runs on a Mac.

Five decoder layers draft a block of eight rows in one forward: the pending
token and seven mask rows, which attend to keys made from the target's
features at the committed positions (`context`) and to the rows before them
in the block. Each sublayer's input and output pass a two-tap convolution
along the block whose coefficients come from the row itself. The target's
vocabulary head scores the rows, and a low-rank selector scores each row's
top candidates given the token before.

Here many blocks of one sequence run together, each anchored at its own
position and seeing the context before it.
"""

import json
from pathlib import Path

import torch
import torch.nn.functional as F
from safetensors.torch import load_file, save_file
from torch import nn

GROUP = 16  # Channels that share a convolution coefficient.


def rms(x, weight, eps=1e-6):
    x = x.float()
    return x * torch.rsqrt(x.pow(2).mean(-1, keepdim=True) + eps) * weight


def rope(x, positions, theta):
    """Rotate [..., rows, dim] by each row's position: the first half of the
    channels against the second."""
    half = x.shape[-1] // 2
    rates = theta ** (-torch.arange(half, device=x.device, dtype=torch.float32) / half)
    angles = positions.to(torch.float32)[..., None] * rates
    cos, sin = angles.cos(), angles.sin()
    a, b = x[..., :half], x[..., half:]
    return torch.cat([a * cos - b * sin, a * sin + b * cos], dim=-1)


class Drafter(nn.Module):
    FROZEN = (
        "fc.weight",
        "hidden_norm.weight",
    )  # What `context` reads: see capture.py.

    def __init__(self, snapshot, embed, head, unfreeze_fc=False):
        """`snapshot` holds config.json and model.safetensors; `embed` and
        `head` are the target's embedding and vocabulary head, which a draft
        shares and never trains."""
        super().__init__()
        snapshot = Path(snapshot)
        self.config = json.loads((snapshot / "config.json").read_text())
        flash = self.config["dflash_config"]
        self.block = flash["block_size"]
        self.mask = flash["mask_token_id"]
        self.candidates = flash["selector_top_k"]
        self.window = self.config["sliding_window"]
        self.heads = self.config["num_attention_heads"]
        self.kv_heads = self.config["num_key_value_heads"]
        self.head_dim = self.config["head_dim"]
        self.theta = self.config["rope_theta"]
        self.depth = self.config["num_hidden_layers"]
        # Parameters under the checkpoint's own names (dots are not allowed
        # in a module's parameter names).
        self.names = {}
        frozen = () if unfreeze_fc else self.FROZEN
        for name, value in load_file(str(snapshot / "model.safetensors")).items():
            key = name.replace(".", "__")
            self.names[name] = key
            self.register_parameter(
                key, nn.Parameter(value.float(), requires_grad=name not in frozen)
            )
        self.embed, self.head = embed, head

    def w(self, name):
        return getattr(self, self.names[name])

    def save(self, directory):
        directory = Path(directory)
        directory.mkdir(parents=True, exist_ok=True)
        tensors = {
            name: self.w(name).detach().to(torch.bfloat16).cpu() for name in self.names
        }
        save_file(tensors, str(directory / "model.safetensors"))
        (directory / "config.json").write_text(json.dumps(self.config, indent=2))

    def features(self, taps):
        """What `context` reads, from the target's features [rows, taps *
        hidden]."""
        return rms(taps @ self.w("fc.weight").T, self.w("hidden_norm.weight"))

    def _split(self, x, heads, weight=None):
        x = x.unflatten(-1, (heads, self.head_dim))
        return x if weight is None else rms(x, weight)

    def _convolve(self, x, delta, base):
        """Two taps along the block: each row's channels and those of the row
        before it, by coefficients `base` shifted by the row's own `delta`."""
        groups = x.unflatten(-1, (-1, GROUP))  # [A, B, groups, 16]
        taps = (
            base.unflatten(-1, (-1, GROUP)) + delta[..., None]
        )  # [A, B, 2, groups, 16]
        before = F.pad(groups[:, :-1], (0, 0, 0, 0, 1, 0))
        return (taps[:, :, 0] * groups + taps[:, :, 1] * before).flatten(-2)

    def forward(self, context, start, tokens, anchors, raw=False):
        """The block rows' final hidden states [A, block, hidden] for blocks
        anchored at positions `anchors` [A] of a sequence.

        `context` [N, hidden] is `features` of positions start .. start + N
        of the sequence (or raw 5-tap features [N, taps * hidden] when `raw`
        is true); a block at p reads those before p, at most `window` of them.
        `tokens` [A] are the tokens at the anchors."""
        if raw:
            context = self.features(context)
        A, B, N = anchors.shape[0], self.block, context.shape[0]
        ids = torch.full((A, B), self.mask, device=anchors.device)
        ids[:, 0] = tokens
        x = self.embed[ids].float()
        places = anchors[:, None] + torch.arange(B, device=anchors.device)  # [A, B]
        at = start + torch.arange(N, device=anchors.device)  # The context's positions.
        seen = (at[None] < anchors[:, None]) & (
            at[None] >= anchors[:, None] - self.window
        )
        ahead = torch.ones(B, B, dtype=torch.bool, device=anchors.device).triu(1)
        share = self.heads // self.kv_heads
        scale = self.head_dim**-0.5
        stream = torch.zeros_like(x)
        for i in range(self.depth):
            p, a = f"layers.{i}.", f"layers.{i}.self_attn."
            lin = lambda name, z: z @ self.w(name).T  # noqa: E731
            stream = stream + x
            h = rms(stream, self.w(p + "input_layernorm.weight"))
            kernel = lin(p + "attention_conv.kernel_projection.weight", h).unflatten(
                -1, (2, 2, -1)
            )
            taps = self.w(p + "attention_conv.base_kernel")
            h = self._convolve(h, kernel[:, :, 0], taps[0])
            q = rope(
                self._split(
                    lin(a + "q_proj.weight", h), self.heads, self.w(a + "q_norm.weight")
                ).transpose(1, 2),
                places[:, None],
                self.theta,
            )  # [A, heads, B, dim]
            k = rope(
                self._split(
                    lin(a + "k_proj.weight", h),
                    self.kv_heads,
                    self.w(a + "k_norm.weight"),
                ).transpose(1, 2),
                places[:, None],
                self.theta,
            )  # [A, kv, B, dim]
            v = self._split(lin(a + "v_proj.weight", h), self.kv_heads).transpose(1, 2)
            # The committed positions' keys and values, the same for every block.
            ck = rope(
                self._split(
                    lin(a + "k_proj.weight", context),
                    self.kv_heads,
                    self.w(a + "k_norm.weight"),
                ).transpose(0, 1),
                at[None],
                self.theta,
            )  # [kv, N, dim]
            cv = self._split(
                lin(a + "v_proj.weight", context), self.kv_heads
            ).transpose(0, 1)
            q = q.unflatten(1, (self.kv_heads, share))  # [A, kv, share, B, dim]
            far = torch.einsum("agsbd,gnd->agsbn", q, ck) * scale
            near = torch.einsum("agsbd,agcd->agsbc", q, k) * scale
            far = far.masked_fill(~seen[:, None, None, None, :], float("-inf"))
            near = near.masked_fill(ahead, float("-inf"))
            weight = torch.softmax(torch.cat([far, near], dim=-1), dim=-1)
            out = torch.einsum("agsbn,gnd->agsbd", weight[..., :N], cv)
            out = out + torch.einsum("agsbc,agcd->agsbd", weight[..., N:], v)
            out = out.flatten(1, 2).transpose(1, 2).flatten(-2)  # [A, B, heads * dim]
            out = lin(a + "o_proj.weight", out)
            out = self._convolve(out, kernel[:, :, 1], taps[1])
            stream = stream + out
            h = rms(stream, self.w(p + "post_attention_layernorm.weight"))
            kernel = lin(p + "mlp_conv.kernel_projection.weight", h).unflatten(
                -1, (2, 2, -1)
            )
            taps = self.w(p + "mlp_conv.base_kernel")
            h = self._convolve(h, kernel[:, :, 0], taps[0])
            x = lin(
                p + "mlp.down_proj.weight",
                F.silu(lin(p + "mlp.gate_proj.weight", h))
                * lin(p + "mlp.up_proj.weight", h),
            )
            x = self._convolve(x, kernel[:, :, 1], taps[1])
        return rms(stream + x, self.w("norm.weight"))

    def logits(self, rows):
        return (rows.to(self.head.dtype) @ self.head.T).float()

    def select(self, rows, unary, ids, before):
        """Scores of each row's candidates `ids` [..., k] with unary logits
        `unary`, given the token `before` [...] each row follows."""
        s = "candidate_selector."
        state = self.w(s + "predecessor_codebook")[before] * (
            rows @ self.w(s + "hidden_projection.weight").T
        )
        return unary + torch.einsum(
            "...r,...kr->...k", state, self.w(s + "successor_codebook")[ids]
        )
