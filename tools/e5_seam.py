#!/usr/bin/env python3
"""Map the seam between Basalt's scheduler (src/program/serve) and its model code.

Read-only: nothing is built or run from the Basalt tree. Python standard library only.

Usage:
    python3 tools/e5_seam.py PATH-TO-BASALT-SRC

Prints Markdown to stdout: the virtual methods of ModelSession, LoadedModel and
ModelAdapter in include/basalt/model/adapter.hpp, where BatchSession
(include/basalt/model/batch_driver.hpp) and the qwen4exp model
(src/models/qwen4exp, include/basalt/models/qwen4exp) override them, where
src/program/serve calls them, the scheduler file list, and the protocol command
words that protocol.cpp and commands.cpp compare against.

Known limit: names are matched as text. A method with the same name in another
class can add a false call site or a false override.
"""

import argparse
import re
import sys
from pathlib import Path

ADAPTER = "include/basalt/model/adapter.hpp"
BATCH_DRIVER = "include/basalt/model/batch_driver.hpp"
SERVE = "src/program/serve"
QWEN_DIRS = ["src/models/qwen4exp", "include/basalt/models/qwen4exp"]
CLASSES = ["ModelSession", "LoadedModel", "ModelAdapter"]


def read_lines(root: Path, rel: str) -> list[str]:
    return (root / rel).read_text(encoding="utf-8").splitlines()


def class_body(lines: list[str], cname: str) -> tuple[int, int]:
    """Return (first_body_line, last_body_line), 1-based inclusive, of `class cname`."""
    start = None
    for i, ln in enumerate(lines):
        if re.match(r"^class %s\b" % re.escape(cname), ln):
            start = i + 1
            break
    if start is None:
        raise SystemExit("class %s not found" % cname)
    for j in range(start, len(lines)):
        if lines[j] == "};":
            return start + 1, j  # body lines start after the class line, end before "};"
    raise SystemExit("end of class %s not found" % cname)


DECL_STOP = re.compile(r"[{;]")


def virtual_methods(lines: list[str], lo: int, hi: int) -> list[dict]:
    """Virtual methods declared in lines[lo-1:hi], excluding destructors."""
    out = []
    i = lo - 1
    while i < hi:
        if re.match(r"\s*virtual\b", lines[i]):
            decl = lines[i]
            j = i
            # a declaration can span several lines: gather up to the first { or ;
            while not DECL_STOP.search(decl) and j + 1 < hi:
                j += 1
                decl += " " + lines[j]
            if not DECL_STOP.search(decl):
                decl += " ;"
            head = DECL_STOP.search(decl).group(0)
            decl = decl[: decl.index(head)]
            m = re.search(r"([A-Za-z_][A-Za-z0-9_]*)\s*\(", decl)
            name = m.group(1) if m else None
            destructor = m is not None and decl[: m.start()].rstrip().endswith("~")
            if name and not destructor:
                pure = bool(re.search(r"=\s*0\b", decl))
                out.append({"name": name, "line": i + 1, "pure": pure})
            i = j
        i += 1
    return out


def override_sites(text: str, name: str) -> list[int]:
    """1-based lines where `name(` appears in a declaration carrying override/final."""
    sites = []
    for m in re.finditer(r"(?<![A-Za-z0-9_])%s\s*\(" % re.escape(name), text):
        tail = text[m.end():]
        stop = DECL_STOP.search(tail)
        part = tail[: stop.start()] if stop else tail[:200]
        if re.search(r"\b(override|final)\b", part):
            sites.append(text.count("\n", 0, m.start()) + 1)
    return sites


def call_sites(text: str, name: str) -> list[int]:
    """1-based lines where NAME( follows -> or . (a call site as text)."""
    return [
        text.count("\n", 0, m.start()) + 1
        for m in re.finditer(r"(?:->|\.)%s\s*\(" % re.escape(name), text)
    ]


def rel_site(root: Path, path: Path, line: int) -> str:
    return "%s:%d" % (path.relative_to(root), line)


def basalt_version(root: Path) -> str:
    """Version string from the tree's CMakeLists.txt `project(basalt VERSION x.y.z)`."""
    try:
        text = (root / "CMakeLists.txt").read_text(encoding="utf-8")
    except OSError:
        return "unknown version"
    m = re.search(r"project\(\s*basalt\s+VERSION\s+([0-9][0-9.]*)", text)
    return m.group(1) if m else "unknown version"


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("basalt_src", type=Path, help="path of the Basalt source tree (read only)")
    args = ap.parse_args()
    root = args.basalt_src.resolve()

    adapter_lines = read_lines(root, ADAPTER)
    adapter_text = "\n".join(adapter_lines) + "\n"
    methods = {}
    for cname in CLASSES:
        lo, hi = class_body(adapter_lines, cname)
        methods[cname] = virtual_methods(adapter_lines, lo, hi)

    # overrides: BatchSession and qwen4exp
    bd_text = (root / BATCH_DRIVER).read_text(encoding="utf-8")
    qwen_files = sorted(
        p
        for d in QWEN_DIRS
        for p in (root / d).rglob("*")
        if p.is_file() and p.suffix in (".hpp", ".cpp")
    )
    qwen_texts = {p: p.read_text(encoding="utf-8") for p in qwen_files}

    # call sites in the scheduler
    serve_files = sorted(
        p for p in (root / SERVE).iterdir() if p.is_file() and p.suffix in (".cpp", ".hpp")
    )
    serve_texts = {p: p.read_text(encoding="utf-8") for p in serve_files}

    calls = {}  # (cname, name) -> list of "rel:line"
    for cname in CLASSES:
        for meth in methods[cname]:
            sites = []
            for p, text in serve_texts.items():
                for ln in call_sites(text, meth["name"]):
                    sites.append(rel_site(root, p, ln))
            calls[(cname, meth["name"])] = sites

    def fmt_sites(sites: list[str]) -> str:
        if not sites:
            return "-"
        head = ", ".join(sites[:6])
        if len(sites) > 6:
            head += " +%d" % (len(sites) - 6)
        return head

    out = []
    w = out.append

    w("# E5a: the seam between Basalt's scheduler and its model code")
    w("")
    w("Built by `tools/e5_seam.py` from Basalt %s (`%s`), read-only." % (basalt_version(root), root))
    w("")

    # ---- a. Methods -------------------------------------------------------
    w("## Methods")
    w("")
    for cname in CLASSES:
        w("### %s" % cname)
        w("")
        w("| method | line | pure | BatchSession | qwen4exp | serve call sites |")
        w("|---|---|---|---|---|---|")
        for meth in methods[cname]:
            name = meth["name"]
            bs = [rel_site(root, root / BATCH_DRIVER, ln) for ln in override_sites(bd_text, name)]
            qw = []
            for p, text in qwen_texts.items():
                for ln in override_sites(text, name):
                    qw.append(rel_site(root, p, ln))
            w(
                "| %s | %s:%d | %s | %s | %s | %s |"
                % (
                    name,
                    ADAPTER,
                    meth["line"],
                    "yes" if meth["pure"] else "no",
                    fmt_sites(bs),
                    fmt_sites(qw),
                    fmt_sites(calls[(cname, name)]),
                )
            )
        w("")

    # ---- b. Used seam -----------------------------------------------------
    def has_override(name: str) -> bool:
        if override_sites(bd_text, name):
            return True
        return any(override_sites(t, name) for t in qwen_texts.values())

    used = [
        m
        for m in methods["ModelSession"]
        if calls[("ModelSession", m["name"])] and has_override(m["name"])
    ]
    used.sort(key=lambda m: (-len(calls[("ModelSession", m["name"])]), m["line"]))
    w("## Used seam")
    w("")
    w("ModelSession methods with at least one call site in %s and an override in" % SERVE)
    w("qwen4exp or BatchSession; sorted by number of call sites. This is the list the")
    w("Rust side must be able to call.")
    w("")
    w("| method | call sites | BatchSession | qwen4exp |")
    w("|---|---|---|---|")
    for m in used:
        name = m["name"]
        bs = [rel_site(root, root / BATCH_DRIVER, ln) for ln in override_sites(bd_text, name)]
        qw = []
        for p, text in qwen_texts.items():
            for ln in override_sites(text, name):
                qw.append(rel_site(root, p, ln))
        w(
            "| %s | %d | %s | %s |"
            % (name, len(calls[("ModelSession", name)]), fmt_sites(bs), fmt_sites(qw))
        )
    w("")

    # ---- c. Never called from serve ---------------------------------------
    never = [
        m["name"]
        for m in methods["ModelSession"]
        if not calls[("ModelSession", m["name"])]
    ]
    w("## Never called from serve")
    w("")
    for name in never:
        w("- %s" % name)
    w("")

    # ---- d. Scheduler files -----------------------------------------------
    w("## Scheduler files")
    w("")
    w("Every file in %s. \"includes\" counts the #include lines that reach B/include" % SERVE)
    w("(targets under basalt/) or a local file of the same directory.")
    w("")
    w("| file | lines | ModelSession methods called | includes |")
    w("|---|---|---|---|")
    total_lines = total_includes = 0
    rows = []
    for p in serve_files:
        text = serve_texts[p]
        lines = text.splitlines()
        nlines = len(lines)
        called = {
            m["name"] for m in methods["ModelSession"] if call_sites(text, m["name"])
        }
        serve_dir = p.parent
        ninc = 0
        for ln in lines:
            m = re.match(r'\s*#\s*include\s+"([^"]+)"', ln)
            if m:
                tgt = m.group(1)
                if tgt.startswith("basalt/") or (serve_dir / tgt).exists():
                    ninc += 1
        rows.append((nlines, p.name, len(called), ninc))
    rows.sort(key=lambda r: (r[0], r[1]))
    for nlines, name, ncalled, ninc in rows:
        total_lines += nlines
        total_includes += ninc
        w("| %s | %d | %d | %d |" % (name, nlines, ncalled, ninc))
    w("| **total** | **%d** |  | **%d** |" % (total_lines, total_includes))
    w("")

    # ---- e. Commands ------------------------------------------------------
    w("## Commands")
    w("")
    w("Protocol command words that %s/protocol.cpp and %s/commands.cpp" % (SERVE, SERVE))
    w("compare against (== or rfind), with file:line.")
    w("")
    w("| command | compared at |")
    w("|---|---|")
    cmp_re = re.compile(r'(?:==\s*"([A-Z][A-Z0-9_]*(?: [A-Z0-9_]+)*)"|rfind\("([A-Z][A-Z0-9_]*(?: [A-Z0-9_]+)*) ?",\s*0\))')
    cmds: dict[str, list[str]] = {}
    for fname in ("protocol.cpp", "commands.cpp"):
        path = root / SERVE / fname
        text = path.read_text(encoding="utf-8")
        for i, ln in enumerate(text.splitlines()):
            if "printf" in ln:
                continue
            for m in cmp_re.finditer(ln):
                word = (m.group(1) or m.group(2)).strip()
                cmds.setdefault(word, []).append("%s:%d" % (fname, i + 1))
    for word in sorted(cmds):
        w("| %s | %s |" % (word, ", ".join(cmds[word])))
    w("")

    print("\n".join(out))


if __name__ == "__main__":
    main()