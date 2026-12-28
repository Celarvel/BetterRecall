"""Audit lists of the repository: long files, tests without a reason, docs that name things which are gone.

    python Scripts/audit.py long [--over 1500]      # files by length, with the largest functions
    python Scripts/audit.py tests [--out FILE]      # tests without a why! line, equal reasons, reasons naming missing files
    python Scripts/audit.py docs                    # paths, symbols and links in docs/ that do not exist
"""
import argparse
import re
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEST = re.compile(r"\s*#\[(tokio::)?test\b")
FN = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))? )?(?:const |async |unsafe |extern \"\w+\" )*fn (\w+)")


def tracked(*where: str) -> list[str]:
    out = subprocess.run(["git", "ls-files", *where], cwd=ROOT, capture_output=True, text=True, encoding="utf-8")
    return [f for f in out.stdout.split("\n") if f]


def lines(rel: str) -> list[str]:
    return (ROOT / rel).read_text(encoding="utf-8", errors="replace").split("\n")


def long_files(over: int) -> None:
    rows = []
    for f in tracked("rust/crates", "Scripts"):
        if not f.endswith((".rs", ".py")):
            continue
        ls = lines(f)
        if len(ls) <= over:
            continue
        own = next((i for i, l in enumerate(ls) if re.match(r"mod \w*tests? \{", l)), len(ls))
        fns = []
        for i, l in enumerate(ls):
            m = FN.match(l)
            if m and not l.rstrip().endswith(";"):
                end = next((k for k in range(i, len(ls)) if ls[k].rstrip() == m[1] + "}"), i)
                fns.append((end - i + 1, m[2]))
        rows.append((len(ls), own, f, sorted(fns, reverse=True)[:3]))
    for n, own, f, fns in sorted(rows, reverse=True):
        print(f"{n:6} ({own} without tests)  {f}  " + ", ".join(f"{name} {k}" for k, name in fns))
    print(f"{len(rows)} files over {over} lines")


def tests(out: str | None) -> None:
    bare, rows, same = [], [], defaultdict(list)
    for f in tracked("rust/crates"):
        if not f.endswith(".rs"):
            continue
        ls = lines(f)
        for i, l in enumerate(ls):
            if not TEST.match(l):
                continue
            j = next((k for k in range(i, min(i + 12, len(ls))) if FN.match(ls[k])), None)
            if j is None:
                continue
            name = FN.match(ls[j])[2]
            ignored = any("#[ignore" in x for x in ls[i:j])
            m = re.search(r'why!\(\s*"((?:[^"\\]|\\.)*)"', "\n".join(ls[j:j + 8]))
            if not m:
                bare.append(f"{f}:{j + 1} {name}{' (ignored)' if ignored else ''}")
                continue
            rows.append(f"{f}:{j + 1}\t{name}\t{'ignored' if ignored else ''}\t{m[1]}")
            same[m[1]].append(f"{f} {name}")
    print(f"{len(rows) + len(bare)} tests, {len(bare)} without a reason")
    print("\n".join("  " + b for b in bare))
    many = {k: v for k, v in same.items() if len(v) > 1}
    print(f"{len(many)} reasons used by more than one test")
    for k, v in sorted(many.items(), key=lambda x: -len(x[1]))[:40]:
        print(f"  {len(v)}x {k[:110]}")
    if out:
        Path(out).write_text("\n".join(rows), encoding="utf-8")


def docs() -> None:
    files = tracked()
    known = set(files) | {str(Path(f).parent).replace("\\", "/") for f in files}
    parents = {p.as_posix() for f in files for p in Path(f).parents}
    known |= parents
    text = {f: "\n".join(lines(f)) for f in files if f.endswith((".rs", ".py", ".toml", ".yml", ".ps1", ".json"))}
    every = "\n".join(text.values())
    words = set(re.findall(r"\w+", every))
    bad = 0
    skip = ("docs/versions/", "docs/bugsweep/", "docs/releases/", "docs/Models/")
    for f in files:
        if not f.endswith(".md") or f.startswith(skip) or "/vendor/" in f or f.startswith("graphify"):
            continue
        for n, l in enumerate(lines(f), 1):
            for target in re.findall(r"\]\(([^)#\s]+)", l):
                if not re.match(r"[a-z]+:", target) and not (ROOT / f).parent.joinpath(target).exists():
                    print(f"{f}:{n} link {target}")
                    bad += 1
            path = None
            for code in re.findall(r"`([^`]+)`", l):
                c = code.replace("\\", "/")
                if re.fullmatch(r"(?:rust|docs|Scripts|\.github)/[\w./*-]+", c):
                    path = c.rstrip("/")
                    if "*" not in c and path not in known:
                        print(f"{f}:{n} path {code}")
                        bad += 1
                        path = None
                elif path in text and re.fullmatch(r"\w+(?:(?:::|\.)\w+)*(?:\(\))?", c):
                    last = re.findall(r"\w+", c)[-1]
                    snake = re.sub(r"([A-Z])", r"_\1", last).lower()
                    if "::" not in c and (last in words or snake in words):
                        continue
                    if last not in text[path]:
                        print(f"{f}:{n} symbol {code} not in {path}" + ("" if last in words else ", nor anywhere"))
                        bad += 1
    print(f"{bad} to look at")


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("long").add_argument("--over", type=int, default=1500)
    sub.add_parser("tests").add_argument("--out")
    sub.add_parser("docs")
    a = ap.parse_args()
    {"long": lambda: long_files(a.over), "tests": lambda: tests(a.out), "docs": docs}[a.cmd]()
