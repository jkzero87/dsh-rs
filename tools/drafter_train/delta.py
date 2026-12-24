"""A trained draft model as the change from the draft it started from, small
enough to send: each changed tensor's difference in int8, a scale a row,
compressed.

    python -m training.qwen4_dflash.delta pack BASE TRAINED OUT
    python -m training.qwen4_dflash.delta unpack BASE OUT DIRECTORY

BASE and TRAINED are draft snapshot directories (config.json,
model.safetensors). Unpacking writes TRAINED's config and its weights to
within a 254th of each row's largest change, well under bf16's own rounding.
"""

import io
import json
import lzma
import sys
from pathlib import Path

import numpy as np


def floats(array):
    """A bf16 array (read as uint16) or any float array, as float32."""
    if array.dtype == np.uint16:
        return (array.astype(np.uint32) << 16).view(np.float32)
    return array.astype(np.float32)


def bf16(array):
    bits = array.astype(np.float32).view(np.uint32)
    return ((bits + 0x7FFF + ((bits >> 16) & 1)) >> 16).astype(np.uint16)


def read(directory):
    """A safetensors file's tensors as numpy arrays, bf16 ones as uint16."""
    raw = (Path(directory) / "model.safetensors").read_bytes()
    size = int.from_bytes(raw[:8], "little")
    header = json.loads(raw[8 : 8 + size])
    kinds = {"BF16": np.uint16, "F16": np.float16, "F32": np.float32}
    out = {}
    for name, entry in header.items():
        if name == "__metadata__":
            continue
        start, end = entry["data_offsets"]
        data = raw[8 + size + start : 8 + size + end]
        out[name] = np.frombuffer(data, kinds[entry["dtype"]]).reshape(entry["shape"])
    return out


def write(tensors, path):
    """bf16 tensors (uint16 arrays) as a safetensors file."""
    header, offset, blobs = {}, 0, []
    for name, value in tensors.items():
        blob = np.ascontiguousarray(value).tobytes()
        header[name] = {"dtype": "BF16", "shape": list(value.shape), "data_offsets": [offset, offset + len(blob)]}
        offset += len(blob)
        blobs.append(blob)
    head = json.dumps(header, separators=(",", ":")).encode()
    head += b" " * (-len(head) % 8)
    with open(path, "wb") as out:
        out.write(len(head).to_bytes(8, "little"))
        out.write(head)
        for blob in blobs:
            out.write(blob)


def pack(base, trained, out):
    before, after = read(base), read(trained)
    arrays = {}
    for name, value in after.items():
        change = floats(value) - floats(before[name])
        if not change.any():
            continue
        rows = change.reshape(change.shape[0], -1) if change.ndim > 1 else change[None]
        scale = np.abs(rows).max(axis=1, keepdims=True) / 127
        scale[scale == 0] = 1
        arrays[name + ".q"] = np.round(rows / scale).astype(np.int8)
        arrays[name + ".s"] = scale.astype(np.float32)
    buffer = io.BytesIO()
    np.savez(buffer, **arrays)
    config = (Path(trained) / "config.json").read_text()
    Path(out).write_bytes(lzma.compress(json.dumps(config).encode() + b"\n" + buffer.getvalue(), preset=6))


def unpack(base, packed, directory):
    data = lzma.decompress(Path(packed).read_bytes())
    head, body = data.split(b"\n", 1)
    arrays = np.load(io.BytesIO(body))
    tensors = read(base)
    for name in list(tensors):
        if name + ".q" in arrays:
            value = floats(tensors[name])
            change = arrays[name + ".q"].astype(np.float32) * arrays[name + ".s"]
            tensors[name] = bf16(value + change.reshape(value.shape))
    directory = Path(directory)
    directory.mkdir(parents=True, exist_ok=True)
    write(tensors, directory / "model.safetensors")
    (directory / "config.json").write_text(json.loads(head))


if __name__ == "__main__":
    {"pack": pack, "unpack": unpack}[sys.argv[1]](*sys.argv[2:])
