"""Write the cases both sides run: real repo files, adversarial files, bash results.

Usage: python3 tools/tool_diff_cases.py OUT_DIR REPO [REPO ...]
"""
import json
import random
import subprocess
import sys
from pathlib import Path

random.seed(8)
out = Path(sys.argv[1]).resolve()
(out / "adv").mkdir(parents=True, exist_ok=True)
cases = []


def read_case(path, lines, limit, kind):
    cases.append({"kind": kind, "path": str(path), "offset": random.randint(1, lines + 2), "limit": limit})


for repo in sys.argv[2:]:
    names = subprocess.check_output(["git", "-C", repo, "ls-files", "-z"]).decode().split("\0")
    for path in (Path(repo).resolve() / name for name in names if name):
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        try:
            data.decode()
        except UnicodeDecodeError:
            continue
        if b"\0" in data:
            continue
        cases.append({"kind": "real", "path": str(path)})
        read_case(path, data.count(b"\n") + 1, random.randint(1, 300), "real")

ATOMS = ["a", "😀", "é", "\r", "\n", "\r\n", "漢", "a" * 1999, "a" * 2000, "a" * 2001,
         "😀" * 1000, "漢" * 700, "\n" * 5, "x" * 90 + "\n", "\ufeff"]
for i in range(3000):
    text = "".join(random.choice(ATOMS) for _ in range(random.randint(0, 40))) * (20 if i % 10 == 0 else 1)
    path = out / "adv" / f"{i}.txt"
    path.write_bytes(text.encode())
    read_case(path, text.count("\n") + 1, random.choice([1, 2, 50, 2000]), "adversarial")


def stream():
    made = {"text": random.choice(["", "a", "a\n", "b\n\n", "err"]), "truncated": random.random() < 0.4}
    if made["truncated"] and random.random() < 0.5:
        made["spillPath"] = "/tmp/s"
    return made


for _ in range(3000):
    signal = random.choice([None, None, "SIGKILL"])
    cases.append({"kind": "bash", "stdout": stream(), "stderr": stream(), "signal": signal,
                  "exitCode": None if signal else random.choice([0, 0, 1, 143]),
                  "timeoutMs": random.choice([None, 5000]), "stopped": random.choice([None, "user"])})

with open(out / "cases.jsonl", "w") as f:
    f.writelines(json.dumps(case) + "\n" for case in cases)
print({kind: sum(c["kind"] == kind for c in cases) for kind in ("real", "adversarial", "bash")})
