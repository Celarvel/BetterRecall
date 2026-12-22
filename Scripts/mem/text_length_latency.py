"""0.4.6 M1: text-length latency runs, one process per layout, and the layout decision.

Runs the ignored worker test `text_length_latency` (rust/crates/br-worker/tests/
memory_breakdown_tests.rs) once per layout, each in its own process so the GPU plugin pool
does not carry over, merges the JSON outputs and prints the M1 decision:

    B (512 only)  when no path is more than 1.5 s slower (p50) than A
    D (512, 320)  when B fails only on the image path or 65-320-token text and D passes all
    C (512, 64)   when B fails only on the query or short text
    otherwise     back to the user (512 + 320 + 64)
    Any p95 over 3 s is flagged even when p50 passes.

Usage (run on the PC being measured; models root = an install's models folder copy):
    python Scripts/mem/text_length_latency.py --models D:/br-models --device gpu
        [--budget 140] [--layouts A,B,C,D] [--out K:/scratch/m1] [--target-dir DIR]
        [--decide-only]

Without --decide-only it calls `cargo test --release -p br-worker --test
--features dev-native-search --test memory_breakdown_tests
text_length_latency -- --ignored --nocapture` per layout. Layout A
runs first; B-D are checked against A's vectors (cosine >= 0.999, the test fails otherwise:
"re-embed needed").
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

LAYOUTS = {
    "A": "64,256,320,512",
    "B": "512",
    "C": "512,64",
    "D": "512,320",
}
DELAY_LIMIT_MS = 1500.0
P95_FLAG_MS = 3000.0
REPO = Path(__file__).resolve().parents[2]


def run_layout(name: str, args: argparse.Namespace, out_dir: Path) -> Path:
    out = out_dir / f"layout-{name}.json"
    env = dict(os.environ)
    env.update(
        {
            "BR_MEM_MODELS": str(args.models),
            "BR_MEM_GRAPH_DEVICE": args.device,
            "BR_TEXT_LENGTHS": LAYOUTS[name],
            "BR_MEM_GRAPH_OUT": str(out),
            "CARGO_INCREMENTAL": "0",
        }
    )
    if args.budget:
        env["BR_MEM_BUDGET"] = str(args.budget)
    if name != "A":
        ref = out_dir / "layout-A.json"
        if ref.is_file():
            env["BR_TEXT_REF"] = str(ref)
    if args.target_dir:
        env["CARGO_TARGET_DIR"] = str(args.target_dir)
    cmd = [
        "cargo", "test", "--release", "-p", "br-worker", "--features", "dev-native-search",
        "--test", "memory_breakdown_tests", "text_length_latency",
        "--", "--ignored", "--nocapture",
    ]
    print(f"== layout {name} ({LAYOUTS[name]})", flush=True)
    r = subprocess.run(cmd, cwd=REPO / "rust", env=env)
    if r.returncode != 0:
        print(f"layout {name}: test failed (exit {r.returncode})", file=sys.stderr)
    return out


def load(out_dir: Path, names: list[str]) -> dict[str, dict]:
    data = {}
    for n in names:
        p = out_dir / f"layout-{n}.json"
        if p.is_file():
            data[n] = json.loads(p.read_text(encoding="utf-8"))
    return data


def p50s(layout: dict) -> dict[str, tuple[float, float, int]]:
    return {r["path"]: (r["p50_ms"], r["p95_ms"], r["tokens"]) for r in layout["rows"]}


def failing_paths(base: dict, other: dict) -> list[str]:
    a, b = p50s(base), p50s(other)
    return [p for p, (v, _, _) in b.items() if p in a and v - a[p][0] > DELAY_LIMIT_MS]


def short_or_query(path: str, tokens: int) -> bool:
    return path == "query" or tokens <= 64


def mid_or_image(path: str, tokens: int) -> bool:
    return path == "image" or 65 <= tokens <= 320


def decide(data: dict[str, dict]) -> str:
    if "A" not in data:
        return "no layout A result: nothing to compare"
    base = data["A"]
    if "B" not in data:
        return "no layout B result"
    fails_b = failing_paths(base, data["B"])
    if not fails_b:
        return "B (512 only)"
    toks = {p: t for p, (_, _, t) in p50s(data["B"]).items()}
    if all(mid_or_image(p, toks.get(p, 0)) for p in fails_b) and "D" in data:
        if not failing_paths(base, data["D"]):
            return "D (512, 320)"
    if all(short_or_query(p, toks.get(p, 0)) for p in fails_b) and "C" in data:
        if not failing_paths(base, data["C"]):
            return "C (512, 64)"
    return f"back to the user: B fails on {', '.join(fails_b)} (option 512 + 320 + 64)"


def report(data: dict[str, dict]) -> None:
    print()
    print(f"{'layout':<6} {'path':<7} {'tokens':>6} {'seq':>5} {'p50_ms':>9} {'p95_ms':>9} "
          f"{'delay':>8} {'priv_mb':>8} {'compile':>8}")
    base = p50s(data["A"]) if "A" in data else {}
    flags = []
    for name, d in data.items():
        for r in d["rows"]:
            delay = r["p50_ms"] - base[r["path"]][0] if r["path"] in base else 0.0
            print(f"{name:<6} {r['path']:<7} {r['tokens']:>6} {r['seq_used']:>5} "
                  f"{r['p50_ms']:>9.1f} {r['p95_ms']:>9.1f} {delay:>8.1f} "
                  f"{r['private_mb']:>8} {r['compile_ms']:>8.0f}")
            if r["p95_ms"] > P95_FLAG_MS:
                flags.append(f"{name}/{r['path']} p95 {r['p95_ms']:.0f} ms")
    print()
    for name, d in data.items():
        print(f"{name}: private after load {d.get('private_after_load_mb')} MB, "
              f"text compile {d.get('text_compile_ms', 0):.0f} ms")
    if flags:
        print("p95 over 3 s: " + "; ".join(flags))
    print(f"\nDecision: {decide(data)}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--models", type=Path, help="models root (BR_MEM_MODELS)")
    ap.add_argument("--device", default="gpu", choices=["gpu", "npu", "cpu"])
    ap.add_argument("--budget", type=int, default=0, help="image token budget (BR_MEM_BUDGET)")
    ap.add_argument("--layouts", default="A,B,C,D")
    ap.add_argument("--out", type=Path, default=Path("K:/scratch/m1-latency"))
    ap.add_argument("--target-dir", type=Path, default=None)
    ap.add_argument("--decide-only", action="store_true", help="only merge existing JSON")
    args = ap.parse_args()
    names = [n.strip().upper() for n in args.layouts.split(",") if n.strip()]
    bad = [n for n in names if n not in LAYOUTS]
    if bad:
        ap.error(f"unknown layouts: {bad}")
    args.out.mkdir(parents=True, exist_ok=True)
    if not args.decide_only:
        if not args.models or not args.models.is_dir():
            ap.error("--models must be an existing models root")
        if "A" in names:
            names = ["A"] + [n for n in names if n != "A"]
        for n in names:
            run_layout(n, args, args.out)
    data = load(args.out, names)
    if not data:
        print("no results", file=sys.stderr)
        return 1
    report(data)
    return 0


if __name__ == "__main__":
    sys.exit(main())
