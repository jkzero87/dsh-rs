# prompt_oracle.py BASALT_DIR : request bodies (JSON, one per line) on stdin ->
# one {"segments":[[text, special], ...]} or {"error": text} per line, from Basalt's own Qwen4 code. No server, no GPU.
import json, sys
sys.path.insert(0, sys.argv[1])
from serve.frontend import TextParts, openai_to_messages
from serve.models.qwen4 import Qwen4
from serve.models.qwen4_encoding import Qwen4ChatEncoder

D = Qwen4()
for line in sys.stdin:
    try:
        messages, tools, kw = openai_to_messages(json.loads(line))
        messages = [dict(m, content=[{"type": "text", "text": p} for p in m["content"].parts])
                    if isinstance(m.get("content"), TextParts) else m for m in messages]
        if "reasoning_effort" in kw:
            kw["reasoning_effort"] = D.effort_level(kw["reasoning_effort"])
        kw = {k: kw[k] for k in ("enable_thinking", "reasoning_effort", "preserve_thinking") if k in kw}
        segs = Qwen4ChatEncoder().encode(messages, tools, add_generation_prompt=True, **kw)
        out = {"segments": [[s.text, s.allow_special] for s in segs if s.text]}
    except Exception as e:
        out = {"error": f"{type(e).__name__}: {e}"}
    print(json.dumps(out, ensure_ascii=False), flush=True)