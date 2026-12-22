# E5 recordings

What Basalt 0.9.0 does with Qwen4-35B-A3B on this machine's GPU, recorded so that the engine core (E5) can be built
and checked on the CPU. The data is in `scratch/e5/` (not in git); this file says how to read it.

| Script | Use |
|---|---|
| `tools/e5read.py NAME` | the reader and the check of one recording, CPU only, standard library only. `all` runs every one |
| `tools/e5rec.py` | made the recordings; needs the GPU, so it runs under `tools/gpu_check.sh` |
| `tools/gpu_check.sh` | stops production, runs one command on the GPU, always brings production back |

Common to all recordings:

- Model: 40 layers (0 to 39), 256 experts per layer (10,240 in total), 8 experts per token and layer, width 2048,
  residual of 4 streams = 8192 values per token.
- Requests are greedy, 256 output tokens, sent straight to the engine child over its line protocol. The prompts are
  `scratch/e5/prompts/NAME.txt`: UTF-8 with the chat template's marks, cut from this repo's sources at commit `12b7cad`.
- `events.jsonl`: one JSON object per line, written by an instrumented copy of Basalt (`scratch/e5/basalt-src`).
  `t`, `t0`, `t1` are milliseconds of one monotonic clock; the first line (`ev: start`) pairs it with Unix time.
- `requests.json`: per request the token ids of the reply, times, draft and expert counts, VRAM, and the engine's own
  last line for it (`BDONE`, or `BADM 0 0` if it was stopped in its prefill).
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

## C4: expert cache (E5e)

Production mode, `scratch/e5/c4/events.jsonl`, the four prompts in order on a fresh engine. An `ev: prompt` line starts
each request (`ids` = its input tokens). Lines before the first one are the engine's own warm-up.

| `ev` | Meaning | Example |
|---|---|---|
| `experts` | one decode step (`win`) and layer | `{"ev":"experts","t":45950687.490,"win":0,"layer":0,"rows":4,"k":8,"ids":[8,223,...],"kind":[0,-1,...],"pcie_bytes":0,"cpu_jobs":6,"plan_ms":0.154,"cpu_ms":0.429,"ext":1}` |
| `swaps` | one round of the adaptive cache, `[layer in, expert in, slot, layer out, expert out]` | `{"ev":"swaps","t":45950710.171,"win":0,"swaps":[[29,96,6668,7,94],...],"bytes_in":23003344,"bytes_out":0}` |
| `pexperts` | one prompt chunk and layer, `use` = `[expert, rows routed to it, where]` | `{"ev":"pexperts","pos":0,"layer":0,"rows":494,"k":8,"use":[[0,11,0],[1,28,1],...],"copied_bytes":...}` |
| `layer_ms` | GPU time of each layer of a prompt chunk | `{"ev":"layer_ms","pos":0,"rows":494,"ms":[40 numbers]}` |

- `ids` and `kind` are row by row, `k` = 8 per row. Where an expert ran: 0 = in VRAM (hit); -1 = on the CPU (miss);
  1 = copied to VRAM for this use. In `pexperts`, `"streamed":1` marks the path for chunks of 15,360 tokens or more,
  which copies every expert that is not in VRAM; there `t` is when the host queued the layer, not when it ran.
- `plan_ms` is the host's planning, `cpu_ms` the CPU experts' run. `cpu_jobs` is the number of CPU jobs.
- **In decode no miss was ever copied: every one ran on the CPU.** VRAM contents change only through `swaps`, which
  run beside the windows. `bytes_out` is small because most victims already have a copy in RAM.
- The engine's "hit rate" counts entries (rows x 8 per layer), not distinct experts, and leaves out the window that reads
  the last prompt tokens. The check proves that these events add up to the engine's own counts exactly.
- Not recorded: the time each swap's copy took on the bus. Only its bytes and the round's start are known.

Used by: E5e. The agent can check on the CPU: replay the `ids` through its own cache policy and compare hits, bytes and
swaps; test the CPU/VRAM split of each layer. Still needs one `gpu_check.sh` run: real copy times and the speed of its
own policy.

## C5: drafter (E5f)

The same run as C4: the `ev: window` lines of `scratch/e5/c4/events.jsonl`, one per decode step.

`{"ev":"window","t0":45951370.399,"t1":45951388.544,"slot":0,"win":35,"pos":612,"rows":5,"kind":"decode","src":"lookup","grammar":0,"match":5,"proposed":[220,17,13,15],"chance":[0.99982,...],"accepted":4,"kept":5,"in":4716,"out":[220,17,13,15,888],"skip":0,"fin":""}`

- `src`: `drafter` (the DFlash2 block drafter), `lookup` (copied from earlier text after a match of `match` tokens) or
  `none` (one row, nothing proposed). `kind: prompt_tail` is the window that reads the last prompt tokens; skip it.
- `in` is the last token already sent, `proposed` the guesses after it, `out` the tokens sent. Rejected ones are
  `proposed[accepted:]`. A step sends the accepted guesses plus one token of the model's own.
- `chance` is the drafter's stated confidence. For `lookup` steps it still holds the drafter's numbers; ignore it.
- `skip` > 0: the drafter was not started for the next step, because lookup already had a match that long.
- `win` joins a step to its `experts` lines.

Used by: E5f. The agent can check on the CPU: its lookup proposals against `proposed` where `src` is `lookup` (the text
so far is the prompt's `ids` plus the `out` lists); its accept rule on every step; its window-size policy from `chance`
and `accepted`. Still needs one `gpu_check.sh` run: the drafter network's own proposals and the speed gained.

## C3: KV memory (E5d)

Production mode, one engine load, six requests in this order. `scratch/e5/c3/timeline.jsonl` is the file to read: the
memory events, the engine's protocol lines and its log lines on one clock (`unix`, seconds).

| Request | What it is | Tokens reused | First token |
|---|---|---|---|
| `k30_a` | system + one 32.7K user message | 0 | 7.77 s |
| `k30_next` | `k30_a`, its answer and a new user turn | 32,745, still in VRAM | 0.13 s |
| `k30_b` | same first 32.7K tokens, but the user message ends differently | **0** | 5.48 s |
| `k30_next2` | another next turn after `k30_a` | 32,745, back from RAM | 0.51 s |
| `k30_sys` | `k30_a` with the first system message changed | 0 | 5.49 s |
| `p100k` | an unrelated 100K prompt | 0 | 18.40 s |

- **Reuse works only from a checkpoint.** The model has recurrent state besides the KV cache, so Basalt can continue only
  where it saved that state: the end of the user turn, 5 tokens before the end of the prompt. `k30_b` shares almost all
  its tokens with `k30_a` and still reuses none.
- `{"unix":...,"what":"kv_grow","t0":...,"t1":...,"cells":[4096,32972],"kv_bytes":[a,b],"expert_slots":[6928,6736],"evicted_experts":[192 numbers],"vram_used":...}`.
  One cell is one token position. An evicted expert is `layer * 256 + expert`. `kv_release` is the same with fewer cells.
- KV and the expert cache share one VRAM budget. A grow takes the cache's last slots; the total stays at about
  15,192 MiB. After a release the slots come back later: no event marks it, but the next event's first
  `expert_slots` value shows it (6709, then 6735).
- `PMATCH <handle> <match>:<held>[:turn]`: the tokens the idle slot could give, and the tokens it holds. It covers the slot
  only: before `k30_next2` it says 0, although the conversation is in RAM.
- `CONV parked=1 ... evictions=N`: conversations kept in RAM and dropped so far. Log lines give the size of each copy to
  RAM (499 to 563 MiB) and its time.

Used by: E5d. The agent can check on the CPU: replay the requests and grows through its own allocator, and compare cells,
slots taken, experts evicted, and which requests reuse what. Still needs one `gpu_check.sh` run: real map, unmap and copy
times, and that VRAM never runs out.
