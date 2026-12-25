#!/usr/bin/env python3
"""E5: the thinking engine — a stdlib-only test double for a model that ends
inside <think>.

Started like the real engine: prints the startup lines (INFO ... and READY),
then loops on stdin speaking the slot protocol and replying with fixed
scripts instead of recordings. --scenario picks the script:

  tool_call        pass 1: reasoning text + the stop token (the model ends
                   inside the thinking); pass 2: a tool call + the stop.
  thinking_twice   pass 1 ends inside the thinking; pass 2 also ends with the
                   stop token — the driver closes the thinking once per
                   request, so the reply ends at the second pass's BDONE.
  normal           one pass: content text + the stop token; no MORE comes.
  leaves           pass 1 ends inside the thinking; pass 2 is an ordinary
                   answer (the client-leave test leaves between the passes).
  budget_tool_call pass 1: reasoning text clipped at the BGEN's max_new (the
                   thinking budget) — the run ends with length inside the
                   reasoning; pass 2: a tool call + the stop.
  budget_answer    pass 1: reasoning, the closing tag, then the answer's
                   start, clipped at the max_new — the run ends with length in
                   the answer; pass 2: the answer goes on + the stop.
  budget_own_max   pass 1: text clipped at the max_new (the request's own
                   max_new is at or under the budget, so the BGEN's max is
                   the request's own); the run ends with length and no MORE
                   comes.

The scenarios for replies that run in slices: one long script, and every BGEN
goes on from where the run before it was clipped. A MORE with a text ends the
script: the next run is a short answer.

  repeats          a thought that says one sentence over and over.
  adds             a thought of 12,000 characters, every word new, then an answer.
  long_answer      a short thought, then an answer of 3,000 characters.
  long_call        a short thought, then a tool call of 3,000 characters.
  cancel_in_more   as adds, but the first MORE is answered only after the
                   BSTOP of a cancel, and the BGEN after it only after a STOP.

The commands:

  PROMPT <nbytes> ... + body   -> "PROMPT <handle> <ntok>" (ntok = nbytes:
                                 the fake's prompt length)
  PMATCH <handle>              -> "PMATCH <handle> 0:0"
  BGEN 0 <max> ... #<handle>   -> the run's lines: RESUME, DONE (17 words),
                                 BADM 0 2, one BT line per token, BDONE. The
                                 first BGEN for a handle runs the pass-1
                                 script; a second BGEN for the same handle
                                 runs the pass-2 script (the reply continued
                                 after a MORE).
  MORE <handle> <len> + body   -> "MORE <handle> <n> <ids...>": the new
                                 prompt length (the old one, the run's tokens
                                 — without its end token when the run ended
                                 with stop, every token when it ended with
                                 length — and the body's ids) and the body's
                                 ids: the whole body is one vocab token when
                                 the vocabulary has it, the way serve encodes
                                 a MORE body.
  STOP                          -> "BADM 0 0" with no BDONE (the E5
                                 recording's cancel during prefill).
  BSTOP 0                        -> nothing here: the runs are synchronous,
                                 so a BSTOP always lands after the run.
  PFREE <handle> / QUIT          -> forget the handle / end the process.

Text is encoded byte by byte through vocab.json with the GPT-2 byte alphabet
(engine-tokenizer's bytealpha): every byte's code point is a vocab entry.

Usage:
  thinking_engine.py --scenario NAME [--stdin-log PATH] [--vocab DIR]
"""

import argparse
import json
import os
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
THINK_CLOSE_TEXT = "</think>"
CALL_OPEN_TEXT = "<tool_call>"
CALL_CLOSE_TEXT = "</tool_call>"
NL_TEXT = "\n"


LONG = {
    "repeats": ("Let me check the list again, once more. " * 400, ""),
    "adds": ("".join("w%d " % i for i in range(4000))[:12000], "the answer is 42"),
    "long_answer": ("let me think", "the answer is " + "".join("a%d " % i for i in range(700))[:3000]),
    "long_call": ("let me think", None),
}
LONG["cancel_in_more"] = LONG["adds"]


class Engine:
    def __init__(self, scenario, vocab_dir, stdin_log, more_grammar=False):
        self.scenario = scenario
        self.more_grammar = more_grammar
        self.script = None      # a long scenario's ids still to come
        with open(os.path.join(vocab_dir, "vocab.json"), encoding="utf-8") as f:
            self.vocab = json.load(f)
        for text in (STOP_TEXT, THINK_CLOSE_TEXT, CALL_OPEN_TEXT, CALL_CLOSE_TEXT):
            if text not in self.vocab:
                raise SystemExit("thinking_engine: the vocabulary lacks %s" % text)
        self.stdin_log = stdin_log
        self.next_handle = 1
        self.handle = None      # the live handle
        self.ntok = 0           # the prompt length the PROMPT reply carries
        self.pass_no = 0        # BGENs seen for the live handle
        self.run_ids = []       # the ids the live run emits
        self.last_finish = "stop"  # how the live run's last BDONE ended
        self.tokens_printed = 0

    # -- encoding ----------------------------------------------------------
    def encode_chars(self, text):
        """Byte by byte through the vocabulary: every byte's code point is a
        vocab entry, so the token bytes spell the text back exactly."""
        ids = []
        for byte in text.encode("utf-8"):
            tok = self.vocab.get(chr(BYTE_TO_CP[byte]))
            if tok is None:
                raise SystemExit(
                    "thinking_engine: the vocabulary lacks the code point for byte %r" % byte)
            ids.append(tok)
        return ids

    def encode_special(self, text):
        """A MORE body: the way serve encodes it as a special segment — the
        whole text is one vocab token when the vocabulary has it; else the
        special literals pass through as their tokens (the wrap text's closing
        </think> is one, the way Basalt's parse_special keeps it) and every
        other byte stands for itself."""
        if text in self.vocab:
            return [self.vocab[text]]
        specials = sorted(
            (STOP_TEXT, THINK_CLOSE_TEXT, CALL_OPEN_TEXT, CALL_CLOSE_TEXT),
            key=len,
            reverse=True,
        )
        ids = []
        i = 0
        while i < len(text):
            for sp in specials:
                if text.startswith(sp, i):
                    ids.append(self.vocab[sp])
                    i += len(sp)
                    break
            else:
                ids.extend(self.encode_chars(text[i: i + 1]))
                i += 1
        return ids

    # -- the scripts -------------------------------------------------------
    def tool_call_ids(self):
        """The tool-call script: the call open, the function, the close, the
        stop — the tool_call scenario's pass 2 and budget_tool_call's."""
        nl = self.vocab[chr(BYTE_TO_CP[ord(NL_TEXT)])]
        return (
            [self.vocab[CALL_OPEN_TEXT]]
            + self.encode_chars("<function=get_weather><parameter=city>")
            + [nl]
            + self.encode_chars("SF")
            + [nl]
            + self.encode_chars("</parameter></function]")
            + [self.vocab[CALL_CLOSE_TEXT]]
            + [self.vocab[STOP_TEXT]]
        )

    def long_ids(self):
        thought, answer = LONG[self.scenario]
        ids = self.encode_chars(thought) + [self.vocab[THINK_CLOSE_TEXT]]
        if answer is None:
            city = "".join("c%d " % i for i in range(700))[:3000]
            ids += (
                [self.vocab[CALL_OPEN_TEXT]]
                + self.encode_chars("\n<function=get_weather>\n<parameter=city>\n%s\n</parameter>\n</function>\n" % city)
                + [self.vocab[CALL_CLOSE_TEXT]]
            )
        else:
            ids += self.encode_chars(answer)
        return ids + [self.vocab[STOP_TEXT]]

    def pass_ids(self, pass_no, max_new):
        if self.scenario in LONG:
            if pass_no == 1:
                self.script = self.long_ids()
            now, self.script = self.script[:max_new], self.script[max_new:]
            return now
        if self.scenario == "normal":
            return self.encode_chars("the answer is 42") + [self.vocab[STOP_TEXT]]
        # The budget scenarios' first pass: the run is clipped at the BGEN's
        # max_new (the thinking budget, or the request's own max_new when it is
        # at or under the budget), so no stop token comes and the run ends with
        # length.
        if self.scenario == "budget_tool_call" and pass_no == 1:
            return self.encode_chars("let me think about this for a while")[:max_new]
        if self.scenario == "budget_answer" and pass_no == 1:
            return (
                self.encode_chars("let me think")
                + [self.vocab[THINK_CLOSE_TEXT]]
                + self.encode_chars("the answer is")
            )[:max_new]
        if self.scenario == "budget_own_max" and pass_no == 1:
            return self.encode_chars("let me think about this")[:max_new]
        if pass_no == 1:
            return self.encode_chars("let me think") + [self.vocab[STOP_TEXT]]
        if self.scenario == "tool_call":
            return self.tool_call_ids()
        if self.scenario == "budget_tool_call":
            return self.tool_call_ids()
        if self.scenario == "budget_answer":
            return self.encode_chars(" answer is 42") + [self.vocab[STOP_TEXT]]
        if self.scenario == "thinking_twice":
            return self.encode_chars("still thinking") + [self.vocab[STOP_TEXT]]
        if self.scenario == "leaves":
            return self.encode_chars("an answer") + [self.vocab[STOP_TEXT]]
        raise SystemExit("thinking_engine: unknown scenario %s" % self.scenario)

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
        self.ntok = len(body)
        self.pass_no = 0
        self.run_ids = []
        self.tokens_printed = 0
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
        self.pass_no += 1
        if self.scenario == "cancel_in_more" and self.pass_no == 2:
            self.expect(b"STOP")
            print("RESUME 0 %d %d" % (self.ntok, max_new), flush=True)
            print("DONE 0 %d 1.0 0.0 cancel 0 0 0 0 0 0 0 0.0 0 0 0 1.0" % self.ntok, flush=True)
            print("BADM 0 0", flush=True)
            return
        self.run_ids = self.pass_ids(self.pass_no, max_new)
        self.tokens_printed = 0
        # The run ends with stop when its last token is the stop token; a run
        # the cap clipped (a budget scenario's first pass) ends with length.
        self.last_finish = (
            "stop"
            if self.run_ids and self.run_ids[-1] == self.vocab[STOP_TEXT]
            else "length"
        )
        # The prompt-phase lines, then BADM, then the run, then the BDONE: the
        # real order (oracle-2: RESUME, DONE, BADM 0 2, BT ..., BDONE). The
        # run is synchronous: a cancel can never land inside it.
        print("RESUME 0 %d %d" % (self.ntok, max_new), flush=True)
        print("DONE 0 %d 1.0 0.0 length 0 0 0 0 0 0 0 0.0 %d 0 0 1.0"
              % (self.ntok, self.ntok), flush=True)
        print("BADM 0 2", flush=True)
        for id_ in self.run_ids:
            print("BT 0 %d" % id_, flush=True)
            self.tokens_printed += 1
        print("BDONE 0 %d %s 2.0 0 0 %d 0 0 0 0"
              % (len(self.run_ids), self.last_finish, len(self.run_ids)), flush=True)

    def on_more(self, line, body):
        words = line.split(" ")
        handle = int(words[1])
        if handle != self.handle:
            print("ERR MORE %d: no run is live under that handle" % handle,
                  flush=True)
            return
        text = body.decode("utf-8")
        if self.scenario == "cancel_in_more":
            self.expect(b"BSTOP 0")
        if text and self.scenario in LONG:
            self.script = self.encode_chars("the answer is 42") + [self.vocab[STOP_TEXT]]
        ids = self.encode_special(text)
        # The new prompt length: the old one, the run's tokens and the added
        # text's ids — as serve computes it: a run that ended with stop loses
        # its end token, a run that ended with length keeps every token (there
        # is no end token to drop).
        kept = (
            len(self.run_ids) - 1 if self.last_finish == "stop" else len(self.run_ids)
        )
        n = self.ntok + kept + len(ids)
        self.ntok = n
        id_words = " ".join(str(i) for i in ids)
        print("MORE %d %d %s" % (handle, n, id_words), flush=True)

    def expect(self, command):
        """The next command, which must be this one: the engine waits for it."""
        line = sys.stdin.buffer.readline().rstrip(b"\n")
        self.log_cmd(line, None)
        if line != command:
            raise SystemExit("thinking_engine: expected %r, got %r" % (command, line))

    def on_stop(self):
        # STOP: the E5 recording's cancel during prefill — "BADM 0 0", no
        # BDONE. The runs here are synchronous, so this only answers a STOP
        # that lands between runs.
        if self.handle is not None:
            print("BADM 0 0", flush=True)

    def on_bstop(self):
        # BSTOP: the runs are synchronous, so by the time a BSTOP arrives the
        # run is over — nothing to stop, nothing printed (the drain in the
        # driver finds the pass's BDONE in the stream already).
        pass

    def on_pfree(self, line):
        h = int(line.split()[1])
        if h == self.handle:
            self.handle = None

    # -- main loop ---------------------------------------------------------
    def run(self):
        # The long scripts need more room than the short ones say they have.
        context = 131072 if self.scenario in LONG else 4096
        more = " more_grammar=1" if self.more_grammar else ""
        print("INFO context=%d batch_slots=1 engine=dsh-e5%s" % (context, more), flush=True)
        print("READY %d stop" % context, flush=True)
        stdin = sys.stdin.buffer
        while True:
            line = stdin.readline()
            if not line:
                break  # EOF
            if line.startswith(b"PROMPT "):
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
            if kind == b"MORE":
                # MORE <handle> <len> followed by <len> bytes of text.
                nbytes = int(cmd_line.split(b" ")[2])
                body = stdin.read(nbytes)
                if len(body) != nbytes:
                    log("MORE announced %d bytes, got %d (EOF)" % (nbytes, len(body)))
                    break
                self.log_cmd(cmd_line, body)
                self.on_more(cmd_line.decode(), body)
                continue
            self.log_cmd(cmd_line, None)
            text = cmd_line.decode()
            if kind == b"PMATCH":
                self.on_pmatch(text)
            elif kind == b"BGEN":
                self.on_bgen(text)
            elif kind == b"BSTOP":
                self.on_bstop()
            elif kind == b"STOP":
                self.on_stop()
            elif kind == b"PFREE":
                self.on_pfree(text)
            elif kind == b"QUIT":
                break
            else:
                pass  # STATS and anything else: never print anything else


def main():
    ap = argparse.ArgumentParser(description="E5 thinking engine")
    ap.add_argument("--scenario", required=True,
                    choices=["tool_call", "thinking_twice", "normal", "leaves",
                             "budget_tool_call", "budget_answer", "budget_own_max", *LONG])
    ap.add_argument("--more-grammar", action="store_true",
                    help="announce more_grammar=1: the driver may run a reply in slices")
    ap.add_argument("--stdin-log", default=None,
                    help="file receiving every stdin command in the recorded format")
    ap.add_argument("--vocab", default="scratch/e2/tok",
                    help="the tokenizer directory (vocab.json)")
    args = ap.parse_args()

    stdin_log = open(args.stdin_log, "wb") if args.stdin_log else None
    engine = Engine(args.scenario, args.vocab, stdin_log, args.more_grammar)
    log("thinking engine: scenario=%s" % args.scenario)
    try:
        engine.run()
    finally:
        if stdin_log is not None:
            stdin_log.close()


if __name__ == "__main__":
    main()