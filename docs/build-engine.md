# Build the engine

Rustia's agent works with any OpenAI-compatible server. This page is for running it on its own model server, with the Rust engine code linked into [Basalt](https://github.com/jesdga95/basalt) 0.11.0.

It needs Linux, an NVIDIA card, CUDA 13, GCC 13 or newer, CMake 3.24 or newer, Rust and [uv](https://docs.astral.sh/uv/). It was built and used on one machine: an RTX 5060 Ti 16 GB with 64 GB of RAM. The steps have not been run yet from an empty machine.

Set the two folders first:

```sh
export RUSTIA=$HOME/dsh-rs
export BASALT=$HOME/basalt-0.11.0
```

1. Build the Rust side:

```sh
cd "$RUSTIA"
cargo build --release -p engine-core -p engine-server
```

2. Get Basalt 0.11.0, apply the patch and add the Rust target:

```sh
git clone --depth 1 --branch v0.11.0 https://github.com/jesdga95/basalt "$BASALT"
cd "$BASALT"
git apply "$RUSTIA/native/e5/capture.patch"
git apply "$RUSTIA/native/e5/vision_card.patch"
git apply "$RUSTIA/native/e5/peer_both_ways.patch"
echo "include($RUSTIA/native/e5/e5.cmake)" >> CMakeLists.txt
uv sync
```

3. Build the engine. `120` is the CUDA architecture of the RTX 50 cards:

```sh
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release -DBASALT_MODELS=qwen4exp -DCMAKE_CUDA_ARCHITECTURES=120
cmake --build build --target basalt-e5 -j
```

4. Download the model and take the tokenizer files out of it:

```sh
uv tool run --from huggingface-hub hf download jesdga/Qwen4-35B-A3B-Basalt Qwen4-35B-A3B-NVFP4.basalt --local-dir models
.venv/bin/python "$RUSTIA/tools/token_oracle.py" "$BASALT" extract models/Qwen4-35B-A3B-NVFP4.basalt "$BASALT/tok"
```

5. Start the server. `api_key` is a text file with a key of your choice on its first line:

```sh
E5_MODE=serve DSH_TOKENIZER_DIR="$BASALT/tok" "$RUSTIA/target/release/engine-server" \
  --listen 127.0.0.1:8094 --api-key-file api_key --model-name qwen4-35b-a3b-nvfp4 \
  -- "$BASALT/bin/basalt-e5" --serve --model models/Qwen4-35B-A3B-NVFP4.basalt \
  --max-context 131072 --kv int8 --drafter dflash2 \
  --max-running 1 --gpu 0 --grammar on --prompt-cache 0 --vision
```

It is ready when `http://127.0.0.1:8094/v1/models` answers with the key.

The GPU work is Basalt's CUDA code (MIT, Copyright (c) 2026 Jesús Gulfo). See [NOTICE](../NOTICE).