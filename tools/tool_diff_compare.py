"""Compare two outputs case by case. Usage: tool_diff_compare.py CASES DSH_OUT RUST_OUT"""
import json
import sys

cases, dsh, rust = ([json.loads(line) for line in open(path)] for path in sys.argv[1:4])
assert len(cases) == len(dsh) == len(rust), (len(cases), len(dsh), len(rust))
for kind in ("real", "adversarial", "bash"):
    rows = [i for i, case in enumerate(cases) if case["kind"] == kind]
    bad = [i for i in rows if dsh[i] != rust[i]]
    print(f"{kind}: {len(bad)} differences in {len(rows)} cases")
    for i in bad[:2]:
        print("  case", json.dumps(cases[i]), "\n  dsh ", repr(dsh[i][-160:]), "\n  rust", repr(rust[i][-160:]))
