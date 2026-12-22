# E5 recordings

What Basalt 0.9.0 does with Qwen4-35B-A3B on this machine's GPU, recorded so that the engine core (E5) can be built
and checked on the CPU. The data is in `scratch/e5/` (not in git); this file says how to read it.

| Script | Use |
|---|---|
| `tools/e5read.py NAME` | the reader and the check of one recording, CPU only, standard library only. `all` runs every one |
| `tools/e5rec.py` | made the recordings; needs the GPU, so it runs under `tools/gpu_check.sh` |
| `tools/gpu_check.sh` | stops production, runs one command on the GPU, always brings production back |

Common to all recordings:

- Model: 40 layers (0 to 39), 256 experts per layer (10,240 in total), 10 experts per token and layer, width 2048,
  residual of 4 streams = 8192 values per token.
- Requests are greedy, 256 output tokens, sent straight to the engine child over its line protocol. The prompts are
  `scratch/e5/prompts/NAME.txt`: UTF-8 with the chat template's marks, cut from this repo's sources at commit `12b7cad`.
- `events.jsonl`: one JSON object per line, written by an instrumented copy of Basalt (`scratch/e5/basalt-src`).
  `t`, `t0`, `t1` are milliseconds of one monotonic clock; the first line (`ev: start`) pairs it with Unix time.
- `requests.json`: per request the token ids of the reply, times, draft and expert counts, VRAM, and the engine's own
  `BDONE` line.
- `stdin.bin`, `stdout.bin`: every byte to and from the engine. `io.tsv` has one row per piece: Unix time, direction
  (`I` to the engine, `O` from it, `E` its log), byte offset, byte length.
- **Production mode is not repeatable**: experts are split between GPU and CPU by measured time, so a greedy reply can
  change between runs. Only C1 (`--reproducible`) is an exact answer to compare with. The others show behaviour.

## C1: first forward pass (E5b)

Recorded with `--reproducible`. Two runs of the copy were equal in everything except clock readings, and the original
binary gave the same tokens and the same top 20 log-probabilities, byte for byte, on all four prompts.

| File in `scratch/e5/c1/reference/` | One line or its format |
|---|---|
| `requests.jsonl` | `{"name": "p500", "input": [248045, ...], "output": [8160, ...]}` |
| `logits.jsonl` | `{"name": "p500", "step": 0, "pos": 498, "ids": [20 ids], "logits": [20 raw logits, largest first]}` |
| `layers.jsonl` | `{"layer": 0, "shape": [494, 8192], "dtype": "bf16", "sha256": "...", "file": "layer_001_pos_0.bf16"}` |
| `layer_NNN_pos_0.bf16` | raw little-endian bf16, row major, [tokens, 8192]; NNN = layer + 1 |

- `pos` is the position of the row that produced the logits; step 0 is the last prompt token.
- `layers.jsonl` covers the first pass of `p500`, layer -1 (the first layer's input) to 39. Full data only for layers
  -1, 0, 20 and 39 (`file` is null for the rest). A row is the residual after the layer: 4 streams of 2048.
- **The first pass does not hold the whole prompt.** Basalt reads all but the last 5 tokens in one chunk, then those 5
  in decode windows. The tensors have the chunk's rows only; the logits cover every reply token.
- A checksum matches only if every bit does. Another kernel order or precision changes the last bits, so compare the
  full tensors with a tolerance and use the checksums only for an exact port.

Used by: E5b. The agent can check on the CPU: tokenizer output against `input`; tensor reading, shapes and the 4-stream
layout; the embedding against layer -1; any CPU forward pass, layer by layer, at layers 0, 20 and 39; greedy selection
and the top 20 order. Still needs one `gpu_check.sh` run: the agent's own GPU kernels against these tensors and logits.
