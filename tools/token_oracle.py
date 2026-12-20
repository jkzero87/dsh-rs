# token_oracle.py BASALT_DIR COMMAND ... : Basalt's own Qwen4 tokenizer, no server and no GPU.
#   extract PACK DIR : write the pack's tokenizer files into DIR
#   classes OUT      : the code point ranges of \p{L} \p{M} \p{N} \s, as the tokenizer's regex module sees them
#   encode DIR       : lines {"segments":[[text, special], ...]} on stdin -> {"ids":[...]}
#   bytes DIR        : one line per token id: its raw bytes in hex
import json, pathlib, sys
root = pathlib.Path(sys.argv[1]).expanduser()
sys.path[:0] = [str(root), str(root / "tools")]
import regex
cmd, args = sys.argv[2], sys.argv[3:]

def load(d):
    import tokenizer as T
    d = pathlib.Path(d)
    vocab = json.loads((d / "vocab.json").read_text(encoding="utf-8"))
    tokens = [None] * len(vocab)
    for t, i in vocab.items():
        tokens[i] = t
    merges = (d / "merges.txt").read_bytes().decode("utf-8").replace("\r\n", "\n").split("\n")
    pre = json.loads((d / "tokenizer.json").read_text(encoding="utf-8"))["pre"]
    return T.Tokenizer(tokens, merges, json.loads((d / "token_type.json").read_text()), pre=pre)

if cmd == "extract":
    from serve.engine.modelfile import ModelFile, tokenizer_files
    out = pathlib.Path(args[1]); out.mkdir(parents=True, exist_ok=True)
    for name, data in tokenizer_files(ModelFile(args[0])).items():
        (out / name).write_bytes(data); print(name, len(data))
elif cmd == "classes":
    res = {}
    for name, pat in (("L", r"\p{L}"), ("M", r"\p{M}"), ("N", r"\p{N}"), ("S", r"\s")):
        rx, ranges = regex.compile(pat), []
        for c in range(0x110000):
            if 0xD800 <= c < 0xE000 or not rx.match(chr(c)):
                continue
            if ranges and ranges[-1][1] == c - 1:
                ranges[-1][1] = c
            else:
                ranges.append([c, c])
        res[name] = ranges; print(name, len(ranges), "ranges")
    pathlib.Path(args[0]).write_text(json.dumps(res))
elif cmd == "encode":
    tok = load(args[0])
    for line in sys.stdin:
        text, plain, cuts = "", [], []
        for t, special in json.loads(line)["segments"]:
            if not special:
                plain.append((len(text), len(text) + len(t)))
            text += t; cuts.append(len(text))
        print(json.dumps({"ids": tok.encode(text, parse_special=True, plain=plain, cuts=cuts[:-1])}), flush=True)
elif cmd == "bytes":
    tok = load(args[0])
    for i in range(len(tok.tokens)):
        print(tok.token_bytes(i).hex())
