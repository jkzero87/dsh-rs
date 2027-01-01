#!/usr/bin/env python3
"""Memory clock offsets for the two RTX 5060 Ti cards, through NVML via ctypes.

Standard library only; calls libnvidia-ml.so.1. Offsets are runtime state: they
die with the driver and nothing here is saved for the next boot; no service is
installed.

Commands:
  show                     per card: index, name, memory clock now and max, and
                           for every pstate NVML reports: memory offset now, min, max
  set N                    apply memory offset N MHz to both cards, in the pstates
                           that accept it (needs root)
  reset                    offset 0 on both cards (needs root)
  steps LOG [--from-line N]
                           stats of the "e5: stop prompt" lines of an engine log

NVML facts checked against NVIDIA's own nvml.h (/usr/local/cuda/include/nvml.h,
CUDA 13.1) and docs.nvidia.com/deploy/nvml-api:
  - struct nvmlClockOffset_v1_t { unsigned version; nvmlClockType_t type;
    nvmlPstates_t pstate; int clockOffsetMHz; int minClockOffsetMHz;
    int maxClockOffsetMHz; }            (nvml.h lines 1158-1166)
  - version value: NVML_STRUCT_VERSION(ClockOffset, 1) =
    sizeof(nvmlClockOffset_v1_t) | (1 << 24)   (nvml.h lines 139-140, 1170)
  - nvmlDeviceGetClockOffsets(device, info): type and pstate in, current/min/max
    offset out                        (nvml.h line 6055; docs group__nvmlDeviceQueries)
  - nvmlDeviceSetClockOffsets(device, info): type, pstate and clockOffsetMHz in;
    requires privileged user          (nvml.h lines 6057-6077)
  - NVML_CLOCK_MEM = 2                (nvml.h lines 1088-1096)
  - NVML_MAX_GPU_PERF_PSTATES = 16    (nvml.h line 1129)
"""

import ctypes
import os
import re
import sys

NVML_SUCCESS = 0
NVML_CLOCK_MEM = 2
MAX_PSTATES = 16  # NVML_MAX_GPU_PERF_PSTATES

# struct nvmlClockOffset_v1_t, nvml.h lines 1158-1166. All fields 4 bytes, so
# the layout has no padding; ctypes gives the same 24 bytes.
class ClockOffset(ctypes.Structure):
    _fields_ = [
        ("version", ctypes.c_uint),
        ("type", ctypes.c_int),        # nvmlClockType_t
        ("pstate", ctypes.c_int),      # nvmlPstates_t
        ("clockOffsetMHz", ctypes.c_int),
        ("minClockOffsetMHz", ctypes.c_int),
        ("maxClockOffsetMHz", ctypes.c_int),
    ]

# NVML_STRUCT_VERSION(ClockOffset, 1), nvml.h lines 139-140.
CLOCK_OFFSET_V1 = ctypes.sizeof(ClockOffset) | (1 << 24)


def load_nvml():
    lib = ctypes.CDLL("libnvidia-ml.so.1")
    lib.nvmlInit_v2.restype = ctypes.c_int
    lib.nvmlInit_v2.argtypes = []
    lib.nvmlDeviceGetCount_v2.restype = ctypes.c_int
    lib.nvmlDeviceGetCount_v2.argtypes = [ctypes.POINTER(ctypes.c_int)]
    lib.nvmlDeviceGetHandleByIndex_v2.restype = ctypes.c_int
    lib.nvmlDeviceGetHandleByIndex_v2.argtypes = [ctypes.c_uint, ctypes.POINTER(ctypes.c_void_p)]
    lib.nvmlDeviceGetName.restype = ctypes.c_int
    lib.nvmlDeviceGetName.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint]
    lib.nvmlDeviceGetClockInfo.restype = ctypes.c_int
    lib.nvmlDeviceGetClockInfo.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_uint)]
    lib.nvmlDeviceGetMaxClockInfo.restype = ctypes.c_int
    lib.nvmlDeviceGetMaxClockInfo.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.POINTER(ctypes.c_uint)]
    lib.nvmlDeviceGetClockOffsets.restype = ctypes.c_int
    lib.nvmlDeviceGetClockOffsets.argtypes = [ctypes.c_void_p, ctypes.POINTER(ClockOffset)]
    lib.nvmlDeviceSetClockOffsets.restype = ctypes.c_int
    lib.nvmlDeviceSetClockOffsets.argtypes = [ctypes.c_void_p, ctypes.POINTER(ClockOffset)]
    return lib


def check(rc, what):
    if rc != NVML_SUCCESS:
        raise RuntimeError(f"{what}: NVML error {rc}")


def cards(lib):
    """[(index, name, handle)] for every card NVML sees."""
    n = ctypes.c_int()
    check(lib.nvmlDeviceGetCount_v2(ctypes.byref(n)), "nvmlDeviceGetCount_v2")
    out = []
    for i in range(n.value):
        h = ctypes.c_void_p()
        check(lib.nvmlDeviceGetHandleByIndex_v2(i, ctypes.byref(h)), f"nvmlDeviceGetHandleByIndex_v2({i})")
        name = ctypes.create_string_buffer(96)  # NVML_DEVICE_NAME_V2_BUFFER_SIZE
        check(lib.nvmlDeviceGetName(h, name, 96), f"nvmlDeviceGetName({i})")
        out.append((i, name.value.decode(), h))
    return out


def one_clock(lib, h, fn):
    v = ctypes.c_uint()
    check(fn(h, NVML_CLOCK_MEM, ctypes.byref(v)), "clock query")
    return v.value


def pstate_offsets(lib, h):
    """{pstate: ClockOffset} for the pstates NVML reports memory offsets for."""
    out = {}
    for p in range(MAX_PSTATES):
        info = ClockOffset(CLOCK_OFFSET_V1, NVML_CLOCK_MEM, p, 0, 0, 0)
        rc = lib.nvmlDeviceGetClockOffsets(h, ctypes.byref(info))
        if rc == NVML_SUCCESS:
            out[p] = info
    return out


def set_offset(lib, h, p, mhz):
    info = ClockOffset(CLOCK_OFFSET_V1, NVML_CLOCK_MEM, p, mhz, 0, 0)
    return lib.nvmlDeviceSetClockOffsets(h, ctypes.byref(info))


def require_root(argv):
    if os.geteuid() == 0:
        return
    print(f"need root; run: sudo python3 {os.path.abspath(__file__)} {' '.join(argv)}")
    sys.exit(2)


def cmd_show(lib):
    for idx, name, h in cards(lib):
        now = one_clock(lib, h, lib.nvmlDeviceGetClockInfo)
        top = one_clock(lib, h, lib.nvmlDeviceGetMaxClockInfo)
        print(f"GPU {idx}: {name}")
        print(f"  memory clock now: {now} MHz, max: {top} MHz")
        states = pstate_offsets(lib, h)
        if not states:
            print("  no performance state reports a memory offset")
        for p, o in states.items():
            print(f"  pstate {p}: offset now {o.clockOffsetMHz:+d} MHz, "
                  f"min {o.minClockOffsetMHz:+d} MHz, max {o.maxClockOffsetMHz:+d} MHz")


def apply_both(lib, table, mhz, label):
    """Set `mhz` on every reported pstate that accepts it, on both cards.
    On any failure, put both cards back to what `before` holds."""
    before = {h: pstate_offsets(lib, h) for _i, _n, h in table}
    applied = []
    for idx, _name, h in table:
        for p, o in before[h].items():
            if o.minClockOffsetMHz <= mhz <= o.maxClockOffsetMHz:
                rc = set_offset(lib, h, p, mhz)
                if rc != NVML_SUCCESS:
                    print(f"{label}: card {idx} pstate {p} failed (NVML error {rc}); "
                          "putting both cards back")
                    rollback(lib, before)
                    sys.exit(1)
                applied.append((idx, p))
    if not applied:
        print(f"{label}: no pstate on any card accepts {mhz} MHz")
        sys.exit(1)
    for idx, _name, h in table:
        after = pstate_offsets(lib, h)
        for p, o in after.items():
            was = before[h][p].clockOffsetMHz
            print(f"card {idx} pstate {p}: offset {was:+d} -> {o.clockOffsetMHz:+d} MHz "
                  f"(min {o.minClockOffsetMHz:+d}, max {o.maxClockOffsetMHz:+d})")


def rollback(lib, before):
    for h, states in before.items():
        for p, o in states.items():
            set_offset(lib, h, p, o.clockOffsetMHz)


def cmd_set(lib, n_str):
    try:
        n = int(n_str)
    except ValueError:
        print(f"set: {n_str} is not an integer")
        sys.exit(1)
    if n < 0:
        print(f"set: refusing a negative offset ({n} MHz)")
        sys.exit(1)
    table = cards(lib)
    for idx, _name, h in table:
        states = pstate_offsets(lib, h)
        if not states:
            print(f"set: card {idx} reports no memory offset states")
            sys.exit(1)
        top = max(o.maxClockOffsetMHz for o in states.values())
        if n > top:
            print(f"set: refusing {n} MHz; card {idx} reports max {top} MHz")
            sys.exit(1)
    apply_both(lib, table, n, "set")


def cmd_reset(lib):
    apply_both(lib, cards(lib), 0, "reset")


E5 = re.compile(
    r"e5: stop prompt (\d+) = (\d+) reused \+ (\d+) read in ([\d.]+) ms, "
    r"(\d+) tokens in ([\d.]+) ms \(([\d.]+) tok/s\), "
    r"drafts (\d+)/(\d+) in (\d+) windows"
)


def cmd_steps(path, from_line):
    rows = []
    last_line = 0
    with open(path, encoding="utf-8", errors="replace") as f:
        for lineno, line in enumerate(f, 1):
            last_line = lineno
            if lineno <= from_line:
                continue
            m = E5.search(line)
            if m:
                tokens, ms, acc, off, win = int(m.group(5)), float(m.group(6)), \
                    int(m.group(8)), int(m.group(9)), int(m.group(10))
                ratio = off / win if win else 0.0
                rows.append((tokens, ms, acc, off, win, ratio))
    print(f"log: {path}")
    if from_line:
        print(f"lines skipped: {from_line} (reading from line {from_line + 1})")
    block("all replies", rows)
    block("below 3 drafts proposed per window", [r for r in rows if r[5] < 3])
    block("3 to 4 drafts proposed per window", [r for r in rows if 3 <= r[5] <= 4])
    block("above 4 drafts proposed per window", [r for r in rows if r[5] > 4])
    print(f"last line number: {last_line}")


def block(title, rows):
    print()
    print(f"== {title} ==")
    replies = len(rows)
    windows = sum(r[4] for r in rows)
    ms = sum(r[1] for r in rows)
    tokens = sum(r[0] for r in rows)
    acc = sum(r[2] for r in rows)
    off = sum(r[3] for r in rows)
    print(f"replies: {replies}")
    print(f"windows: {windows}")
    if windows:
        print(f"ms per window: {ms / windows:.1f}")
        print(f"drafts proposed per window: {off / windows:.1f}")
        print(f"drafts accepted per window: {acc / windows:.1f}")
    if ms:
        print(f"tok/s: {tokens / ms * 1000:.1f}")


def main():
    argv = sys.argv[1:]
    if not argv:
        print(__doc__.strip().splitlines()[0])
        print("usage: vram_clock.py show | set N | reset | steps LOG [--from-line N]")
        sys.exit(2)
    cmd = argv[0]
    if cmd == "steps":
        if len(argv) < 2:
            print("usage: vram_clock.py steps LOG [--from-line N]")
            sys.exit(2)
        from_line = 0
        rest = argv[2:]
        if rest and rest[0] == "--from-line":
            if len(rest) < 2:
                print("--from-line needs a number")
                sys.exit(2)
            from_line = int(rest[1])
        cmd_steps(argv[1], from_line)
        return
    if cmd in ("set", "reset"):
        require_root(argv[:2])
    lib = load_nvml()
    rc = lib.nvmlInit_v2()
    if rc != NVML_SUCCESS:
        print(f"nvmlInit_v2 failed: NVML error {rc}")
        sys.exit(1)
    if cmd == "show":
        cmd_show(lib)
    elif cmd == "set":
        if len(argv) < 2:
            print("usage: vram_clock.py set N")
            sys.exit(2)
        cmd_set(lib, argv[1])
    elif cmd == "reset":
        cmd_reset(lib)
    else:
        print(f"unknown command: {cmd}")
        sys.exit(2)


if __name__ == "__main__":
    main()