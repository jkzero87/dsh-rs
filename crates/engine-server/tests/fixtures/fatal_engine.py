#!/usr/bin/env python3
"""The engine-server crate's test double (2026-12-31): the slot protocol with
the prompt length and the run's answer under the test's control.

Started like the real engine: prints the startup lines (INFO ... and READY),
then loops on stdin speaking the slot protocol (the shape tools/image_engine.py
speaks, without images):

  PROMPT <nbytes> ... + body     -> "PROMPT <handle> <ntok>": the first PROMPT
                                    carries --prompt-ntok N when given, the
                                    later ones the body length.
  PMATCH <handle>                -> "PMATCH <handle> 0:0"
  BGEN 0 <max> ... #<handle>     -> the first BGEN answers --err-bgen TEXT with
                                    "ERR <TEXT>" instead of the run; every
                                    later BGEN runs (one pass: content text +
                                    the stop token), in the real order:
                                    RESUME, DONE (17 words), BADM 0 2, BT ...,
                                    BDONE.
  STOP                           -> "BADM 0 0" with no BDONE.
  BSTOP 0                        -> nothing here: the runs are synchronous.
  PFREE <handle> / QUIT          -> forget the handle / end the process.

Text is encoded byte by byte through vocab.json with the GPT-2 byte alphabet
(engine-tokenizer's bytealpha), as tools/image_engine.py does.

Usage:
  fatal_engine.py [--context N] [--prompt-ntok N] [--err-bgen TEXT]
                  [--stdin-log PATH] [--vocab DIR]
"""

import argparse
import sys


def log(msg):
    print(msg, file=sys.stderr, flush=True)


def build_byte_to_cp():
    """The GPT-2 byte alphabet, as engine-tokenizer's bytealpha builds it:
    the printable bytes stand for themselves, the rest stand for 256+n in
    ascending byte order."""
    mp = {}
    bs = []
    b = 0x21
    while b < 0x7F:
        bs.append(b)
        b += 1
    b = 0xA1
    while b < 0xAD:
        bs.append(b)
        b += 1
    b = 0xAE
    while b <= 0xFF:
        bs.append(b)
        b += 1
    for x in bs:
        mp[x] = x
    n = 0
    for b in range(256):
        if b not in mp:
            mp[b] = 256 + n
            n += 1
    return mp


BYTE_TO_CP = build_byte_to_cp()

STOP_TEXT = "<|im_end|>"


class Engine:
    def __init__(self, vocab_dir, stdin_log, context, prompt_ntok, err_bgen):
        import json
        import os
        with open(os.path.join(vocab_dir, "vocab.json"), encoding="utf-8") as f:
            self.vocab = json.load(f)
        if STOP_TEXT not in self.vocab:
            raise SystemExit("fatal_engine: the vocabulary lacks %s" % STOP_TEXT)
        self.stdin_log = stdin_log
        self.context = context        # the INFO line's context=
        self.prompt_ntok = prompt_ntok  # the first PROMPT's ntok, None: body length
        self.err_bgen = err_bgen      # the first BGEN's "ERR <text>", None: runs
        self.next_handle = 1
        self.handle = None            # the live handle
        self.ntok = 0                 # the prompt length the PROMPT reply carries
        self.prompts = 0              # the PROMPTs seen so far
        self.bgens = 0                # the BGENs seen so far

    # -- encoding ----------------------------------------------------------
    def encode_chars(self, text):
        """Byte by byte through the vocabulary: every byte's code point is a
        vocab entry, so the token bytes spell the text back exactly."""
        ids = []
        for byte in text.encode("utf-8"):
            tok = self.vocab.get(chr(BYTE_TO_CP[byte]))
            if tok is None:
                raise SystemExit(
                    "fatal_engine: the vocabulary lacks the code point for byte %r" % byte)
            ids.append(tok)
        return ids

    # -- stdin logging: same format as the recorded stdin.log --------------
    def log_cmd(self, line, body):
        if self.stdin_log is None:
            return
        self.stdin_log.write(line)
        self.stdin_log.write(b"\n")
        if body is not None:
            self.stdin_log.write(body)
        self.stdin_log.flush()

    # -- commands ----------------------------------------------------------
    def on_prompt(self, body):
        self.handle = self.next_handle
        self.next_handle += 1
        self.prompts += 1
        if self.prompt_ntok is not None and self.prompts == 1:
            self.ntok = self.prompt_ntok
        else:
            self.ntok = len(body)
        print("PROMPT %d %d" % (self.handle, self.ntok), flush=True)

    def on_pmatch(self, line):
        h = int(line.split()[1])
        print("PMATCH %d 0:0" % h, flush=True)

    def on_bgen(self, line):
        # BGEN 0 <max> <keys...> #<handle>: every key starts with a space, so
        # the third word is the max alone.
        words = line.split(" ")
        handle = int(line.rsplit("#", 1)[1].strip())
        max_new = int(words[2])
        if handle != self.handle:
            log("BGEN for handle %d, live is %s" % (handle, self.handle))
            return
        self.bgens += 1
        if self.err_bgen is not None and self.bgens == 1:
            print("ERR %s" % self.err_bgen, flush=True)
            return
        run_ids = self.encode_chars("the answer is 42") + [self.vocab[STOP_TEXT]]
        # The prompt-phase lines, then BADM, then the run, then the BDONE: the
        # real order (oracle-2). The run is synchronous: a cancel can never
        # land inside it.
        print("RESUME 0 %d %d" % (self.ntok, max_new), flush=True)
        print("DONE 0 %d 1.0 0.0 length 0 0 0 0 0 0 0 0.0 %d 0 0 1.0"
              % (self.ntok, self.ntok), flush=True)
        print("BADM 0 2", flush=True)
        for id_ in run_ids:
            print("BT 0 %d" % id_, flush=True)
        print("BDONE 0 %d stop 2.0 0 0 %d 0 0 0 0"
              % (len(run_ids), len(run_ids)), flush=True)

    def on_stop(self):
        if self.handle is not None:
            print("BADM 0 0", flush=True)

    def on_pfree(self, line):
        h = int(line.split()[1])
        if h == self.handle:
            self.handle = None

    # -- main loop ---------------------------------------------------------
    def run(self):
        print("INFO context=%d batch_slots=1 engine=dsh-e5" % self.context, flush=True)
        print("READY %d stop" % self.context, flush=True)
        stdin = sys.stdin.buffer
        while True:
            line = stdin.readline()
            if not line:
                break  # EOF
            if line.startswith(b"PROMPT "):
                # PROMPT <len> followed by exactly <len> bytes of body (not by
                # a line).
                nbytes = int(line.split(b" ", 2)[1])
                body = stdin.read(nbytes)
                if len(body) != nbytes:
                    log("PROMPT announced %d bytes, got %d (EOF)" % (nbytes, len(body)))
                    break
                self.log_cmd(line.rstrip(b"\n"), body)
                self.on_prompt(body)
                continue
            cmd_line = line.rstrip(b"\n")
            if not cmd_line:
                continue
            kind = cmd_line.split(b" ", 1)[0]
            self.log_cmd(cmd_line, None)
            text = cmd_line.decode()
            if kind == b"PMATCH":
                self.on_pmatch(text)
            elif kind == b"BGEN":
                self.on_bgen(text)
            elif kind == b"BSTOP":
                pass  # the runs are synchronous: a BSTOP lands after the run
            elif kind == b"STOP":
                self.on_stop()
            elif kind == b"PFREE":
                self.on_pfree(text)
            elif kind == b"QUIT":
                break
            else:
                pass  # STATS and anything else: never print anything else


def main():
    ap = argparse.ArgumentParser(description="the engine-server crate's test engine")
    ap.add_argument("--context", type=int, default=4096,
                    help="the INFO line's context= (the driver's max_context)")
    ap.add_argument("--prompt-ntok", type=int, default=None,
                    help="the first PROMPT carries N instead of the body length")
    ap.add_argument("--err-bgen", default=None,
                    help="the first BGEN is answered with ERR <text> instead of the run")
    ap.add_argument("--stdin-log", default=None,
                    help="file receiving every stdin command in the recorded format")
    ap.add_argument("--vocab", default="assets/qwen4-tokenizer",
                    help="the tokenizer directory (vocab.json)")
    args = ap.parse_args()

    stdin_log = open(args.stdin_log, "wb") if args.stdin_log else None
    engine = Engine(args.vocab, stdin_log, args.context, args.prompt_ntok,
                    args.err_bgen)
    log("fatal engine: context=%s prompt_ntok=%s err_bgen=%s"
        % (args.context, args.prompt_ntok, args.err_bgen))
    try:
        engine.run()
    finally:
        if stdin_log is not None:
            stdin_log.close()


if __name__ == "__main__":
    main()