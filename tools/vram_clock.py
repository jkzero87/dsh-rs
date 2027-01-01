#!/usr/bin/env python3
"""Memory and core clock offsets for the two RTX 5060 Ti cards, through NVML via ctypes.

Standard library only; calls libnvidia-ml.so.1. Offsets are runtime state: they
die with the driver and nothing here is saved for the next boot; no service is
installed.

Commands:
  show                     per card: index, name, memory and core clock now and max, and
                           for every pstate NVML reports: offset now, min, max (both clocks)
  set N                    apply memory offset N MHz to both cards, in the pstates
                           that accept it (needs root)
  core N                   apply core (graphics) offset N MHz to both cards, in the
                           pstates that accept it (needs root)
  reset                    offset 0 on memory and core on both cards (needs root)
  core-reset               offset 0 on core on both cards (needs root)
  steps LOG [--from-line N] [--to-line N]
                           stats of the "e5: stop prompt" and "e5: length prompt" lines
                           of an engine log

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
  - clock type in, per domain: NVML_CLOCK_GRAPHICS = 0 is the core/graphics clock
    domain and NVML_CLOCK_MEM = 2 the memory domain; the offset calls take the type
    in the struct, so the core commands pass NVML_CLOCK_GRAPHICS
                            (nvml.h lines 1088-1096; the deprecated nvmlDeviceSet/
                             GetGpcClkVfOffset path, nvml.h 8989 and 6014, is the
                             same graphics domain)
  - NVML_MAX_GPU_PERF_PSTATES = 16    (nvml.h line 1129)
"""

import ctypes
import os
import re
import sys

NVML_SUCCESS = 0
NVML_CLOCK_GRAPHICS = 0  # core / graphics clock domain
NVML_CLOCK_MEM = 2       # memory clock domain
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


def one_clock(lib, h, fn, ctype):
    v = ctypes.c_uint()
    check(fn(h, ctype, ctypes.byref(v)), "clock query")
    return v.value


def pstate_offsets(lib, h, ctype):
    """{pstate: ClockOffset} for the pstates NVML reports offsets for, one clock
    domain (`ctype` is NVML_CLOCK_MEM or NVML_CLOCK_GRAPHICS)."""
    out = {}
    for p in range(MAX_PSTATES):
        info = ClockOffset(CLOCK_OFFSET_V1, ctype, p, 0, 0, 0)
        rc = lib.nvmlDeviceGetClockOffsets(h, ctypes.byref(info))
        if rc == NVML_SUCCESS:
            out[p] = info
    return out


def set_offset(lib, h, p, mhz, ctype):
    info = ClockOffset(CLOCK_OFFSET_V1, ctype, p, mhz, 0, 0)
    return lib.nvmlDeviceSetClockOffsets(h, ctypes.byref(info))


def uniform(states):
    """True if every pstate in `states` has the same offset now/min/max."""
    if not states:
        return False
    first = next(iter(states.values()))
    return all(o.clockOffsetMHz == first.clockOffsetMHz
               and o.minClockOffsetMHz == first.minClockOffsetMHz
               and o.maxClockOffsetMHz == first.maxClockOffsetMHz
               for o in states.values())


def require_root(argv):
    if os.geteuid() == 0:
        return
    print(f"need root; run: sudo python3 {os.path.abspath(__file__)} {' '.join(argv)}")
    sys.exit(2)


def show_offsets(lib, h, ctype, what):
    states = pstate_offsets(lib, h, ctype)
    if not states:
        print(f"  no performance state reports a {what}")
        return
    if uniform(states):
        o = next(iter(states.values()))
        print(f"  all {len(states)} pstates: offset now {o.clockOffsetMHz:+d} MHz, "
              f"min {o.minClockOffsetMHz:+d} MHz, max {o.maxClockOffsetMHz:+d} MHz")
    else:
        for p, o in states.items():
            print(f"  pstate {p}: offset now {o.clockOffsetMHz:+d} MHz, "
                  f"min {o.minClockOffsetMHz:+d} MHz, max {o.maxClockOffsetMHz:+d} MHz")


def cmd_show(lib):
    for idx, name, h in cards(lib):
        print(f"GPU {idx}: {name}")
        mem_now = one_clock(lib, h, lib.nvmlDeviceGetClockInfo, NVML_CLOCK_MEM)
        mem_top = one_clock(lib, h, lib.nvmlDeviceGetMaxClockInfo, NVML_CLOCK_MEM)
        print(f"  memory clock now: {mem_now} MHz, max: {mem_top} MHz")
        show_offsets(lib, h, NVML_CLOCK_MEM, "memory offset")
        core_now = one_clock(lib, h, lib.nvmlDeviceGetClockInfo, NVML_CLOCK_GRAPHICS)
        core_top = one_clock(lib, h, lib.nvmlDeviceGetMaxClockInfo, NVML_CLOCK_GRAPHICS)
        print(f"  core clock now: {core_now} MHz, max: {core_top} MHz")
        show_offsets(lib, h, NVML_CLOCK_GRAPHICS, "core offset")


def snapshot(lib, table, ctype):
    """({handle_value: {pstate: ClockOffset}}, {handle_value: handle}) for one
    clock domain, taken before any write so a failure can be undone."""
    states, handles = {}, {}
    for _i, _n, h in table:
        states[h.value] = pstate_offsets(lib, h, ctype)
        handles[h.value] = h
    return states, handles


def rollback(lib, states, handles, ctype):
    for hval, per_state in states.items():
        h = handles[hval]
        for p, o in per_state.items():
            set_offset(lib, h, p, o.clockOffsetMHz, ctype)


def report(lib, table, before, ctype, label):
    for idx, _name, h in table:
        after = pstate_offsets(lib, h, ctype)
        if uniform(after):
            o = next(iter(after.values()))
            print(f"card {idx}: offset now {o.clockOffsetMHz:+d} MHz on all "
                  f"{len(after)} pstates (min {o.minClockOffsetMHz:+d}, "
                  f"max {o.maxClockOffsetMHz:+d})")
        else:
            for p, o in after.items():
                was = before[h.value][p].clockOffsetMHz
                print(f"card {idx} pstate {p}: offset {was:+d} -> "
                      f"{o.clockOffsetMHz:+d} MHz "
                      f"(min {o.minClockOffsetMHz:+d}, max {o.maxClockOffsetMHz:+d})")


def apply_offset(lib, table, ctype, mhz, label):
    """Apply offset `mhz` of clock domain `ctype` to both cards, in every reported
    pstate that accepts it. Refuse below 0 or above the maximum a card reports;
    on any failure put both cards back to what the snapshot holds."""
    if mhz < 0:
        print(f"{label}: refusing a negative offset ({mhz} MHz)")
        sys.exit(1)
    before, handles = snapshot(lib, table, ctype)
    for idx, _name, h in table:
        states = before[h.value]
        if not states:
            print(f"{label}: card {idx} reports no offset states for this clock")
            sys.exit(1)
        top = max(o.maxClockOffsetMHz for o in states.values())
        if mhz > top:
            print(f"{label}: refusing {mhz} MHz; card {idx} reports max {top} MHz")
            sys.exit(1)
    applied = []
    for idx, _name, h in table:
        for p, o in before[h.value].items():
            if o.minClockOffsetMHz <= mhz <= o.maxClockOffsetMHz:
                rc = set_offset(lib, h, p, mhz, ctype)
                if rc != NVML_SUCCESS:
                    print(f"{label}: card {idx} pstate {p} failed (NVML error {rc}); "
                          "putting both cards back")
                    rollback(lib, before, handles, ctype)
                    sys.exit(1)
                applied.append((idx, p))
    if not applied:
        print(f"{label}: no pstate on any card accepts {mhz} MHz")
        sys.exit(1)
    report(lib, table, before, ctype, label)


def parse_n(label, n_str):
    try:
        return int(n_str)
    except ValueError:
        print(f"{label}: {n_str} is not an integer")
        sys.exit(1)


def cmd_set(lib, n_str):
    apply_offset(lib, cards(lib), NVML_CLOCK_MEM, parse_n("set", n_str), "set")


def cmd_core(lib, n_str):
    apply_offset(lib, cards(lib), NVML_CLOCK_GRAPHICS, parse_n("core", n_str), "core")


def cmd_reset(lib):
    apply_offset(lib, cards(lib), NVML_CLOCK_MEM, 0, "reset")
    apply_offset(lib, cards(lib), NVML_CLOCK_GRAPHICS, 0, "reset")


def cmd_core_reset(lib):
    apply_offset(lib, cards(lib), NVML_CLOCK_GRAPHICS, 0, "core-reset")


E5 = re.compile(
    r"e5: (?:stop|length) prompt (\d+) = (\d+) reused \+ (\d+) read in ([\d.]+) ms, "
    r"(\d+) tokens in ([\d.]+) ms \(([\d.]+) tok/s\), "
    r"drafts (\d+)/(\d+) in (\d+) windows"
)


def cmd_steps(path, from_line, to_line):
    rows = []
    last_line = 0
    with open(path, encoding="utf-8", errors="replace") as f:
        for lineno, line in enumerate(f, 1):
            last_line = lineno
            if lineno <= from_line:
                continue
            if to_line is not None and lineno > to_line:
                break
            m = E5.search(line)
            if m:
                tokens, ms, acc, off, win = int(m.group(5)), float(m.group(6)), \
                    int(m.group(8)), int(m.group(9)), int(m.group(10))
                ratio = off / win if win else 0.0
                rows.append((tokens, ms, acc, off, win, ratio))
    print(f"log: {path}")
    if from_line:
        print(f"lines skipped: {from_line} (reading from line {from_line + 1})")
    if to_line is not None:
        print(f"lines limited to: {to_line}")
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
        print("usage: vram_clock.py show | set N | core N | reset | core-reset "
              "| steps LOG [--from-line N] [--to-line N]")
        sys.exit(2)
    cmd = argv[0]
    if cmd == "steps":
        if len(argv) < 2:
            print("usage: vram_clock.py steps LOG [--from-line N] [--to-line N]")
            sys.exit(2)
        from_line, to_line = 0, None
        rest = argv[2:]
        i = 0
        while i < len(rest):
            if rest[i] == "--from-line":
                if i + 1 >= len(rest):
                    print("--from-line needs a number")
                    sys.exit(2)
                from_line = int(rest[i + 1])
                i += 2
            elif rest[i] == "--to-line":
                if i + 1 >= len(rest):
                    print("--to-line needs a number")
                    sys.exit(2)
                to_line = int(rest[i + 1])
                i += 2
            else:
                print(f"steps: unknown option {rest[i]}")
                sys.exit(2)
        cmd_steps(argv[1], from_line, to_line)
        return
    if cmd in ("set", "core", "reset", "core-reset"):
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
    elif cmd == "core":
        if len(argv) < 2:
            print("usage: vram_clock.py core N")
            sys.exit(2)
        cmd_core(lib, argv[1])
    elif cmd == "reset":
        cmd_reset(lib)
    elif cmd == "core-reset":
        cmd_core_reset(lib)
    else:
        print(f"unknown command: {cmd}")
        sys.exit(2)


if __name__ == "__main__":
    main()