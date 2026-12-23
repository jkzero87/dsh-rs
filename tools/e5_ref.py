#!/usr/bin/env python3
"""e5_ref.py - the E5b reference comes from Basalt's own server.

It starts the engine (--bin) with the common flags given after "--" and speaks its line protocol on its
stdin and stdout, one request at a time. For each name of --names it reads the input ids from --ref, sends
"GEN <max-new> <id,id,...>" (no sampling keys: greedy), collects the ids of the "T <id>" lines until the
request ends (its DONE line), and only then sends the next one. It writes OUT/requests.jsonl (name, input,
output) and the engine's stderr goes to OUT/ref.err.

It fails - printing the reason and the last 20 lines of ref.err, ending the engine and exiting 1 - on an ERR
line, on a request with no T line, on an engine that exits early, or on 5 minutes without output. It never
leaves the engine running, also on Ctrl+C or SIGTERM.

  e5_ref.py --bin BIN --ref REF --names "a b c" --out OUT --max-new 128 -- <common flags...>

The protocol it follows is the one tools/e5rec.py reads from the engine: READY means the engine is ready, a
request ends with its DONE line, QUIT (or a closed stdin) ends the engine.
"""
import argparse
import json
import os
import queue
import signal
import subprocess
import sys
import threading
import time

SILENCE_S = 300.0          # 5 minutes without output is a failure
_EMPTY = object()          # "q.get timed out, no line yet"
STOP = False               # set by a signal handler; the read loops check it


class Fail(Exception):
    """The engine or the run failed; .reason is what gets printed."""

    def __init__(self, reason):
        super().__init__(reason)
        self.reason = reason


def _on_signal(signum, frame):
    global STOP
    STOP = True


def _report(reason, outdir):
    """Print the reason and the last 20 lines of OUT/ref.err."""
    print(f"e5_ref: {reason}", file=sys.stderr)
    try:
        with open(os.path.join(outdir, "ref.err"), errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return
    if lines:
        print("e5_ref: the last 20 lines of ref.err:", file=sys.stderr)
        for line in lines[-20:]:
            print(f"e5_ref:   {line}", file=sys.stderr)


def parse_args(argv):
    if "--" not in argv:
        print("e5_ref: the engine flags go after '--'", file=sys.stderr)
        sys.exit(2)
    cut = argv.index("--")
    head, flags = argv[:cut], argv[cut + 1:]
    if not flags:
        print("e5_ref: no engine flags after '--'", file=sys.stderr)
        sys.exit(2)
    ap = argparse.ArgumentParser(prog="e5_ref.py", description="Record a reference from Basalt --serve.")
    ap.add_argument("--bin", required=True, help="the engine binary (basalt, or a fake engine)")
    ap.add_argument("--ref", required=True, help="requests.jsonl carrying each name's input ids")
    ap.add_argument("--names", required=True, help="the request names, in the order to run them")
    ap.add_argument("--out", required=True, help="the output directory (requests.jsonl, ref.err)")
    ap.add_argument("--max-new", type=int, default=128, help="the GEN max_new (default 128)")
    return ap.parse_args(head), flags


def load_inputs(ref, names):
    """The input ids of each name, in the order given; missing names are an error."""
    want, found = list(names), {}
    try:
        with open(ref, errors="replace") as f:
            for line in f:
                line = line.strip()
                if not line:
                    continue
                value = json.loads(line)
                name = value.get("name")
                if name in want and name not in found:
                    found[name] = value["input"]
    except (OSError, ValueError, KeyError) as e:
        raise Fail(f"cannot read {ref}: {e}")
    missing = [n for n in want if n not in found]
    if missing:
        raise Fail(f"{ref} carries no request for {', '.join(missing)}")
    return {n: found[n] for n in want}


class Engine:
    """One engine process and its line protocol: a pump thread feeds stdout lines to a queue."""

    def __init__(self, binary, flags, outdir):
        self.errpath = os.path.join(outdir, "ref.err")
        self.errf = open(self.errpath, "wb")
        self.q = queue.Queue()
        self.beat = time.time()          # the last time the engine said anything on stdout
        try:
            self.proc = subprocess.Popen([binary, *flags], stdin=subprocess.PIPE,
                                         stdout=subprocess.PIPE, stderr=self.errf)
        except OSError as e:
            self.errf.close()
            raise Fail(f"cannot start {binary}: {e}")
        self.pump = threading.Thread(target=self._pump, daemon=True)
        self.pump.start()

    def _pump(self):
        try:
            for raw in self.proc.stdout:
                self.beat = time.time()
                self.q.put(raw.decode(errors="replace").rstrip("\r\n"))
        except (OSError, ValueError):
            pass
        finally:
            self.q.put(None)             # the engine's stdout reached its end

    def send(self, line):
        try:
            self.proc.stdin.write(line.encode() + b"\n")
            self.proc.stdin.flush()
        except (BrokenPipeError, OSError):
            code = self.proc.poll()
            raise Fail(f"the engine exited early (exit {code})" if code is not None
                       else "cannot write to the engine")

    def read_line(self):
        """The next stdout line, one at a time. An ERR line, an early exit, a signal or 5 minutes of
        silence raise Fail; INFO and other lines come back to the caller, which decides what they mean."""
        while True:
            if STOP:
                raise Fail("interrupted by a signal")
            try:
                item = self.q.get(timeout=0.5)
            except queue.Empty:
                item = _EMPTY
            if item is _EMPTY:
                if self.proc.poll() is not None:      # the engine is gone: take whatever it left in order
                    try:
                        item = self.q.get_nowait()
                    except queue.Empty:
                        item = None
                elif time.time() - self.beat > SILENCE_S:
                    raise Fail(f"no output from the engine for {SILENCE_S:g} seconds")
                else:
                    continue
            if item is None:
                try:
                    code = self.proc.wait(timeout=10)
                except subprocess.TimeoutExpired:      # stdout closed while the engine lives: end it
                    self.proc.kill()
                    code = self.proc.wait()
                raise Fail(f"the engine exited early (exit {code})")
            if item.startswith("ERR"):
                raise Fail(f"the engine said: {item}")
            return item

    def wait_ready(self):
        while True:
            if self.read_line().startswith("READY"):
                return

    def generate(self, name, ids, max_new):
        """One greedy request: GEN <max_new> <ids>, then the T ids until the request's DONE line."""
        self.send(f"GEN {max_new} " + ",".join(str(i) for i in ids))
        out = []
        while True:
            line = self.read_line()
            if line.startswith("T "):
                parts = line.split()
                if len(parts) >= 2:
                    try:
                        out.append(int(parts[1]))
                    except ValueError:
                        pass
            elif line.startswith("DONE"):
                break
        if not out:
            raise Fail(f"the engine carried no T line for {name}")
        return out

    def shutdown(self):
        """End the engine and never leave it running: QUIT, then terminate, then kill."""
        p = self.proc
        if p.poll() is None:
            try:
                p.stdin.write(b"QUIT\n")
                p.stdin.flush()
            except (BrokenPipeError, OSError):
                pass
            try:
                p.stdin.close()
            except OSError:
                pass
            try:
                p.wait(timeout=10)
            except subprocess.TimeoutExpired:
                p.terminate()
                try:
                    p.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()
        try:
            self.pump.join(timeout=2)
        except RuntimeError:
            pass
        for handle in (p.stdout, self.errf):
            try:
                handle.close()
            except (OSError, AttributeError):
                pass


def main(argv):
    args, flags = parse_args(argv)
    names = [n for n in args.names.replace(",", " ").split() if n]
    if not names:
        print("e5_ref: --names carries no name", file=sys.stderr)
        return 2
    try:
        inputs = load_inputs(args.ref, names)
    except Fail as e:
        print(f"e5_ref: {e.reason}", file=sys.stderr)
        return 2
    os.makedirs(args.out, exist_ok=True)
    reqpath = os.path.join(args.out, "requests.jsonl")

    eng = None
    rc = 0
    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)
    try:
        eng = Engine(args.bin, flags, args.out)
        eng.wait_ready()
        with open(reqpath, "w") as w:
            for name in names:
                out = eng.generate(name, inputs[name], args.max_new)
                w.write(json.dumps({"name": name, "input": inputs[name], "output": out}) + "\n")
                w.flush()
    except Fail as e:
        _report(e.reason, args.out)
        rc = 130 if STOP else 1
    except KeyboardInterrupt:
        _report("interrupted by a signal", args.out)
        rc = 130
    except OSError as e:
        _report(f"cannot drive the engine: {e}", args.out)
        rc = 1
    finally:
        if eng is not None:
            eng.shutdown()
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))