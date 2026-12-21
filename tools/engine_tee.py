#!/usr/bin/env python3
"""E4-tee: a pass-through wrapper between the Basalt Python server and its real engine.

The server starts its engine as `[engine_bin, "--serve", *args]` (serve/engine/process.py:364, through
serve/engine/lifeline.py). With `--engine-bin` pointing here, the server starts this script instead;
the script runs the real binary (env ENGINE_TEE_REAL) with exactly the same argv (the args after the
script name) and the same env, and records every byte each way, so real daily use becomes the oracle
for the Rust server.

  * "--serve" NOT in the args (the --list-flags and --gpu-plan probes): os.execv of the real binary —
    nothing recorded, no behaviour change.
  * "--serve": the real binary runs as a child with pipes for stdin and stdout (stderr inherited).
    Two threads copy bytes unchanged: our stdin -> child stdin (os.read chunks, flush every chunk) and
    child stdout -> our stdout (line by line, flush every line). Each direction is also appended
    unchanged to its own file in ENGINE_TEE_DIR/<YYYYmmdd-HHMMSS>-<pid>/: stdin.log and stdout.log,
    flushed every write. On our stdin EOF the child's stdin is closed. SIGTERM and SIGINT are
    forwarded to the child. The tee exits with the child's exit code (128+n when the child died of
    signal n, the shell convention).

The child gets PR_SET_PDEATHSIG=SIGKILL (ctypes prctl in preexec_fn, the same recipe lifeline.py uses
for the engines it starts), so it never outlives the tee — even when the tee itself is killed.
If ENGINE_TEE_DIR cannot be written, one warning goes to stderr and everything still passes through:
recording must never break production.
"""
from __future__ import annotations

import ctypes
import os
import signal
import subprocess
import sys
import threading
import time

PR_SET_PDEATHSIG = 1          # linux prctl(2): the signal sent to this process when its parent dies
SIGKILL = 9

try:
    _prctl = ctypes.CDLL(None, use_errno=True).prctl
    _prctl.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
except OSError:
    _prctl = None

_TEE_PID = os.getpid()


def _pdeathsig() -> None:
    """preexec_fn of the engine child: SIGKILL when the tee ends, so the engine never outlives it.
    The getppid recheck covers a parent that died between fork and prctl (lifeline.py:71-81)."""
    if _prctl is not None:
        _prctl(PR_SET_PDEATHSIG, SIGKILL, 0, 0, 0)
        if os.getppid() != _TEE_PID:
            os.kill(os.getpid(), SIGKILL)


def open_logs(tee_dir: str | None):
    """(stdin.log, stdout.log) opened for append in a fresh <YYYYmmdd-HHMMSS>-<pid> dir, or None.
    Any problem: one warning to stderr and None — the run continues without recording."""
    if not tee_dir:
        print("engine_tee: ENGINE_TEE_DIR is not set; passing through without recording",
              file=sys.stderr, flush=True)
        return None
    try:
        run_dir = os.path.join(tee_dir, f"{time.strftime('%Y%m%d-%H%M%S')}-{_TEE_PID}")
        os.makedirs(run_dir, exist_ok=True)
        return (open(os.path.join(run_dir, "stdin.log"), "ab"),
                open(os.path.join(run_dir, "stdout.log"), "ab"))
    except OSError as e:
        print(f"engine_tee: cannot record under {tee_dir} ({e}); passing through without recording",
              file=sys.stderr, flush=True)
        return None


def pump_in(child_stdin, stdin_log) -> None:
    """Our stdin -> the child's stdin, unchanged, flush every chunk. On our EOF, close the child's
    stdin so it ends like an engine whose server went away."""
    try:
        while True:
            data = os.read(0, 1 << 16)
            if not data:
                break
            child_stdin.write(data)
            child_stdin.flush()
            if stdin_log is not None:
                stdin_log.write(data)
                stdin_log.flush()
    except OSError:
        pass                                   # the child died mid-write: its exit code decides ours
    finally:
        try:
            child_stdin.close()
        except OSError:
            pass


def pump_out(child_stdout, stdout_log, child) -> None:
    """The child's stdout -> our stdout, unchanged, line by line, flush every line; the same bytes
    to stdout.log. If our stdout is gone (the server died), stop forwarding and end the child:
    nothing would read its output, and an engine must not sit on the GPU for a dead server."""
    out = sys.stdout.buffer
    try:
        while True:
            line = child_stdout.readline()
            if not line:
                break
            out.write(line)
            out.flush()
            if stdout_log is not None:
                stdout_log.write(line)
                stdout_log.flush()
    except OSError:
        try:
            child.terminate()
        except OSError:
            pass


def main() -> int:
    real = os.environ.get("ENGINE_TEE_REAL")
    args = sys.argv[1:]
    if not real:
        print("engine_tee: ENGINE_TEE_REAL is not set; nothing to run", file=sys.stderr, flush=True)
        return 2
    if "--serve" not in args:
        # a probe (--list-flags, --gpu-plan, ...): replace ourselves with the real binary, unrecorded
        try:
            os.execv(real, [real] + args)
        except OSError as e:
            print(f"engine_tee: cannot exec {real}: {e}", file=sys.stderr, flush=True)
            return 127

    logs = open_logs(os.environ.get("ENGINE_TEE_DIR"))
    stdin_log, stdout_log = logs if logs else (None, None)
    try:
        child = subprocess.Popen([real] + args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 preexec_fn=_pdeathsig)
    except OSError as e:
        print(f"engine_tee: cannot start {real}: {e}", file=sys.stderr, flush=True)
        return 127

    def forward(signum, _frame):
        try:
            child.send_signal(signum)          # the child ends, and we end with its code
        except OSError:
            pass

    signal.signal(signal.SIGTERM, forward)
    signal.signal(signal.SIGINT, forward)

    t_in = threading.Thread(target=pump_in, args=(child.stdin, stdin_log),
                            name="tee-stdin", daemon=True)
    t_out = threading.Thread(target=pump_out, args=(child.stdout, stdout_log, child),
                             name="tee-stdout", daemon=True)
    t_in.start()
    t_out.start()

    code = child.wait()
    t_out.join(timeout=5)                      # the child's last lines reach us before we end
    # t_in may still block on our stdin; it is a daemon thread and ends with the process. The logs
    # were flushed on every write, so the process exit cannot lose recorded bytes.
    if code < 0:
        return 128 - code                      # the child died of a signal: the shell convention
    return code


if __name__ == "__main__":
    sys.exit(main())