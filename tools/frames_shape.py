#!/usr/bin/env python3
"""Compare the SHAPE of two SDK-protocol recordings (piece 5 oracle).

A recording is the JSONL written by tools/sdk_probe.py or by the Rust driver
(crates/dsh-driver): one {"t_ms", "dir", "frame"} object per line.

The shape keeps what must be identical between two runs of the same prompt and
drops what legitimately differs (timestamps, ids, session ids, message ids,
model text):

  out frames:  the request method, or "response" for an answer to a server request
  in frames:   "response", or the notification method plus, for session.event,
               the event type and, for session.status, the status

Outgoing and incoming frames are compared as two separate sequences, because
their interleaving depends on timing (session/wait can be sent before or after
the first events arrive).

Usage:
  frames_shape.py A.jsonl            print A's shape
  frames_shape.py A.jsonl B.jsonl    exit 0 if the shapes are equal, else print a diff and exit 1
"""
import difflib
import json
import sys


def shape(path):
    outgoing, incoming = [], []
    for line in open(path, encoding="utf-8"):
        if not line.strip():
            continue
        row = json.loads(line)
        frame = row["frame"]
        if not isinstance(frame, dict):
            incoming.append("unparsed")
            continue
        method = frame.get("method")
        if row["dir"] == "out":
            outgoing.append(method if method else "response")
        elif method is None:
            incoming.append("response")
        elif method == "session.event":
            incoming.append(f"session.event {frame['params']['event']['type']}")
        elif method == "session.status":
            incoming.append(f"session.status {frame['params']['status']}")
        else:
            incoming.append(method)
    return outgoing, incoming


def main(argv):
    if len(argv) == 2:
        outgoing, incoming = shape(argv[1])
        print("out:", " | ".join(outgoing))
        print("in:")
        for item in incoming:
            print("  ", item)
        return 0
    if len(argv) != 3:
        print(__doc__.strip().splitlines()[-2])
        return 2
    a_out, a_in = shape(argv[1])
    b_out, b_in = shape(argv[2])
    equal = True
    for label, a, b in (("out", a_out, b_out), ("in", a_in, b_in)):
        if a == b:
            print(f"{label}: equal ({len(a)} frames)")
        else:
            equal = False
            print(f"{label}: DIFFERENT ({len(a)} vs {len(b)} frames)")
            for line in difflib.unified_diff(a, b, argv[1], argv[2], lineterm=""):
                print("  ", line)
    return 0 if equal else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
