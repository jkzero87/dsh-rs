#!/usr/bin/env python3
"""A minimal slot-protocol engine for the --word-bias test.

It reports its vocabulary in the INFO line (`logit_bias=<VOCAB>`, the word the
real Basalt prints — session_engine.cpp's print_info), holds one prompt, and
answers every BGEN with a one-token run that ends at "stop" (no BT lines, so the
driver never opens a continuation). The commands it reads go to --stdin-log, one
line each (the PROMPT body right after its line), so the test can read the BGEN
the driver sent. Not a model: a fixed script, like the other test engines.
"""
import sys

VOCAB = 248320
CONTEXT = 4096
NTOK = 5  # the prompt length the PROMPT reply carries (< CONTEXT)


def main():
    stdin_log = None
    args = sys.argv[1:]
    if "--stdin-log" in args:
        stdin_log = open(args[args.index("--stdin-log") + 1], "ab")

    def log(line):
        if stdin_log is None:
            return
        stdin_log.write(line + b"\n")
        stdin_log.flush()

    print("INFO logit_bias=%d context=%d engine=dsh-e5" % (VOCAB, CONTEXT), flush=True)
    print("READY %d stop" % CONTEXT, flush=True)
    stdin = sys.stdin.buffer
    handle = 0
    while True:
        line = stdin.readline()
        if not line:
            break  # EOF
        if line.startswith(b"PROMPT "):
            nbytes = int(line.split(b" ", 2)[1])
            body = stdin.read(nbytes)
            if len(body) != nbytes:
                break  # a partial body: the log stops here for now
            log(line.rstrip(b"\n"))  # the body itself is not logged: the test
                                   # reads command lines only
            handle += 1
            print("PROMPT %d %d" % (handle, NTOK), flush=True)
            continue
        cmd = line.rstrip(b"\n")
        if not cmd:
            continue
        kind = cmd.split(b" ", 1)[0]
        log(cmd)
        if kind == b"PMATCH":
            print("PMATCH %d 0:%d" % (handle, NTOK), flush=True)
        elif kind == b"BGEN":
            # The prompt-phase lines, then BADM, the run, then BDONE — the real
            # order (oracle-2: RESUME, DONE, BADM 0 2, BT ..., BDONE), as
            # thinking_engine.py emits them. One BT token keeps the reply's
            # count whole.
            print("RESUME 0 %d 100" % NTOK, flush=True)
            print("DONE 0 %d 1.0 0.0 length 0 0 0 0 0 0 0 0.0 %d 0 0 1.0"
                  % (NTOK, NTOK), flush=True)
            print("BADM 0 2", flush=True)
            print("BT 0 15", flush=True)
            print("BDONE 0 1 stop 2.0 0 0 1 0 0 0 0", flush=True)
        elif kind == b"MORE":
            # MORE <handle> <len> followed by <len> bytes of text: the driver
            # asks when a thought closes. Answer with the new length and two
            # ids; the body itself is not logged.
            stdin.read(int(cmd.split(b" ")[2]))
            print("MORE %d %d 15 15" % (handle, NTOK + 1), flush=True)
        elif kind == b"QUIT":
            break  # the driver's Inner::drop ends the process with QUIT
        # BSTOP and PFREE need no answer; the driver only writes them.
    if stdin_log is not None:
        stdin_log.close()


if __name__ == "__main__":
    main()