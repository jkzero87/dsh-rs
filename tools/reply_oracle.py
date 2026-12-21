# reply_oracle.py [--raw] BASALT_DIR TOK_DIR : lines {"ids":[...], "tools":[...], "thinking":bool, "capped":bool} on stdin ->
# {"steps":[[event, ...], ...]}: what Basalt's own Qwen4 reply parser emits at each token, plus one last step for finish().
# Events: ["reasoning", text] ["content", text] ["tool_start", name] ["tool_args", text] ["tool_call", name, arguments]
# --raw: write every event exactly as Basalt's parser returns it -- no merging of neighbouring
# events of one kind. The default output (plain) merges them.
import json, pathlib, sys
raw_mode = "--raw" in sys.argv[1:]
argv = [a for a in sys.argv[1:] if a != "--raw"]
root = pathlib.Path(argv[0]).expanduser()
sys.path[:0] = [str(root), str(root / "tools")]
import tokenizer as T
from serve.frontend import LITERAL_TAGS
from serve.models.qwen4 import MARKED, Qwen4
from serve.util.text import Detokenizer

d = pathlib.Path(argv[1])
vocab = json.loads((d / "vocab.json").read_text(encoding="utf-8"))
tokens = [None] * len(vocab)
for t, i in vocab.items():
    tokens[i] = t
tok = T.Tokenizer(tokens, (d / "merges.txt").read_bytes().decode("utf-8").replace("\r\n", "\n").split("\n"),
                  json.loads((d / "token_type.json").read_text()), pre="qwen4")
marks = {tok.encode(tag, parse_special=True)[0]: LITERAL_TAGS[tag] for tag in MARKED}

def plain(events):
    out = []
    for e in events:
        if e.kind == "tool_start":
            out.append([e.kind, e.call.name])
        elif e.kind == "tool_call":
            out.append([e.kind, e.call.name, e.call.arguments])
        elif out and out[-1][0] == e.kind:      # neighbours of one kind are one event
            out[-1][1] += e.text
        elif e.text:
            out.append([e.kind, e.text])
    return out

def raw(events):
    out = []
    for e in events:
        if e.kind == "tool_start":
            out.append([e.kind, e.call.name])
        elif e.kind == "tool_call":
            out.append([e.kind, e.call.name, e.call.arguments])
        else:
            out.append([e.kind, e.text])
    return out

emit = raw if raw_mode else plain

for line in sys.stdin:
    r = json.loads(line)
    tools = [t.get("function", t) for t in r.get("tools") or []]
    parser = Qwen4().parser(r.get("thinking", True), tools, stream_tools=True)
    detok = Detokenizer(tok, marks)
    steps = [emit(parser.feed(detok.push(i))) for i in r["ids"]]
    steps.append(emit(parser.finish(capped=r.get("capped", False))))
    print(json.dumps({"steps": steps}, ensure_ascii=False), flush=True)
