#!/usr/bin/env python3
"""The engine fixture for the /v1/models fields test (2026-12-31): the
startup lines the driver reads at spawn and nothing else.

Started like the real engine: prints the INFO line (with context=) and the
READY line, then stays alive. The arguments the test hands it --model and
--gpu are engine-server's to read, not the engine's to answer: they are
accepted and ignored (parse_known_args), so a command line that carries
them starts exactly like one that does not.

Usage:
  models_engine.py [--context N]
"""

import argparse
import time


def main():
    ap = argparse.ArgumentParser(description="the /v1/models fields test engine")
    ap.add_argument("--context", type=int, default=131072,
                    help="the INFO line's context= (the driver's max_context)")
    args, _unknown = ap.parse_known_args()
    print("INFO context=%d batch_slots=1 engine=dsh-e5" % args.context, flush=True)
    print("READY %d stop" % args.context, flush=True)
    # /v1/models needs no slot protocol: stay alive until killed.
    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()