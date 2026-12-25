# SPDX-License-Identifier: AGPL-3.0-only
# Copyright (c) Celarvel
"""Stage the Embedding 1.2 NSFW head for Celarvel/BetterRecall-models: only the files that change.

Writes under OUT: embeddinggemma-2/manifest.json, embeddinggemma-2/nsfw_head.fp32.onnx, nsfw_head.int8.onnx and
README.md. Starts from the manifest and README of the models repo's current revision (BASE) and the two head folders
of BetterRecall-Embedding-1.2 (SRC/fp16 and SRC/int8, each with manifest.json, nsfw_head.json, nsfw_head.onnx).
id, revision, textRevision and every graph hash stay as they are, so no installed index is embedded again.
Stops when a graph hash, a head hash or the calibration does not fit. Uploads nothing, needs no network.

Usage: python Scripts/models/stage_emb12.py --base DIR [--src DIR] [--out DIR] [--check]
"""
import argparse
import copy
import json
import shutil
import sys
from pathlib import Path

from common import sha256

RELEASE = "1.2"
SOURCE = "https://huggingface.co/Celarvel/BetterRecall-Embedding-1.2"
SOURCE_REV = "4f03a87442e91beeff9f41fa959d28a839d7ed29"
COMP = "embeddinggemma-2"
TOKENS = ["70", "140", "280"]
HEADS = {
    "fp16": ("nsfw_head.fp32.onnx", "42a241d46cba2bb1d0aa93e7a42bc599cc0b63126e6d52938464b4b65e62a35c"),
    "int8": ("nsfw_head.int8.onnx", "d4faf6f8ac8d4cbb9e4ad19ceb90d5dac9debfccb089bafb1d8dc6abb77694f0"),
}
GRAPHS = {
    "text.fp16.onnx": "8b976ce28303b3d199deda22d5b13f6aae05cb4c79b04dd0bffb20ce598bd0fd",
    "text.int8.onnx": "c83bfb9daf913bb5b7c0aae5812f1099cea860101d7f200e47a9e276dc621aca",
    "vision.fp16.onnx": "6a973784a155b260ac9d9ba215ae9afed2e9d7a9feebbccd334925215b66d7c0",
    "vision.int8.onnx": "cfc0c04b1c44319acd1ba03f9cc295afcde8b6eeeffb6eab4c644852489ed2d0",
    "embed_tokens.bf16": "56ebbdbfd706c827f3fae1d97aa39135c7ddc0f1e6d9b12f8565f84bbfbda877",
    "tokenizer.model": "e594c8a90eb08d8bda498ff4747977dc827ae0c3c56b5c0d41a605a22d02ef03",
}
README_OLD_CLAIM = """source and revision, tensor names, preprocessing) and the upstream `LICENSE`. No weights were retrained or fine-tuned;
they were only converted (OpenVINO IR, ONNX, INT8 quantisation) by the scripts in
"""
README_NEW_CLAIM = """source and revision, tensor names, preprocessing) and the upstream `LICENSE`. `embeddinggemma-2/` is fine-tuned, see
its row below. The files were converted (OpenVINO IR, ONNX, INT8 quantisation) by the scripts in
"""


def load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def dump(value: dict) -> bytes:
    return (json.dumps(value, indent=2) + "\n").encode("utf-8")


def stage_heads(src: Path, dst: Path) -> tuple[dict, dict]:
    entries, calibrations = {}, {}
    for build, (name, want) in HEADS.items():
        head = src / build / "nsfw_head.onnx"
        got = sha256(head)
        if got != want:
            raise SystemExit(f"{head}: SHA-256 {got}, expected {want} ({SOURCE} at {SOURCE_REV})")
        spec = load(src / build / "manifest.json")["nsfwHead"]
        meta = load(src / build / "nsfw_head.json")
        if spec["version"] != RELEASE or (spec["input"], spec["output"]) != ("vector", "scores"):
            raise SystemExit(f"{build}: head is version {spec['version']}, {spec['input']} -> {spec['output']}")
        if spec["calibration"] != meta["calibration"] or sorted(spec["calibration"]) != sorted(TOKENS):
            raise SystemExit(f"{build}: calibration of manifest.json and nsfw_head.json differ, or a budget is missing")
        if not spec["blockBorderline"]:
            raise SystemExit(f"{build}: the head does not block borderline")
        shutil.copyfile(head, dst / name)
        entries[name] = {"file": name, "size": head.stat().st_size, "sha256": got}
        calibrations[build] = spec["calibration"]
    return entries, calibrations


def new_manifest(base: dict, entries: dict, calibrations: dict) -> dict:
    hashes = {e["file"]: e["sha256"] for e in base["files"]}
    for name, want in GRAPHS.items():
        if hashes.get(name) != want:
            raise SystemExit(f"{name}: the models repo has {hashes.get(name)}, Embedding {RELEASE} has {want}")
    out = copy.deepcopy(base)
    out["release"] = RELEASE
    out["source"] = SOURCE
    head = out["nsfwHead"]
    head["version"] = RELEASE
    if set(head["builds"]) != set(calibrations):
        raise SystemExit(f"builds differ: {sorted(head['builds'])} and {sorted(calibrations)}")
    for build, calibration in calibrations.items():
        if head["builds"][build]["file"] != HEADS[build][0]:
            raise SystemExit(f"{build}: unexpected head file {head['builds'][build]['file']}")
        head["builds"][build]["calibration"] = calibration
    out["files"] = [entries.get(e["file"], e) for e in base["files"]]
    if not set(entries) <= {e["file"] for e in out["files"]}:
        raise SystemExit("the current manifest lists no head files")
    return out


def new_readme(text: str, manifest: dict, manifest_size: int) -> str:
    if text.count(README_OLD_CLAIM) != 1:
        raise SystemExit("README.md: the 'No weights were retrained' sentence changed, edit it by hand")
    size = (sum(e["size"] for e in manifest["files"]) + manifest_size) / 1e9
    row = (
        f"| `{COMP}/` | [Celarvel/BetterRecall-Embedding-{RELEASE}]({SOURCE}), fine-tuned from google/embeddinggemma-2 "
        f"(`{manifest['textRevision'][:8]}`) | `{SOURCE_REV[:8]}` | Apache-2.0 | {size:.2f} GB | Image and text vectors, "
        "ONNX fp16 and int8: `text`, `vision` (70/140/280 tokens), bf16 token table. `nsfw_head` labels an image vector "
        f"safe, borderline or NSFW; credits for its training images are in [`ATTRIBUTION.csv`]({SOURCE}/blob/main/ATTRIBUTION.csv). |"
    )
    lines = text.replace(README_OLD_CLAIM, README_NEW_CLAIM).split("\n")
    rows = [i for i, line in enumerate(lines) if line.startswith(f"| `{COMP}/` |")]
    if len(rows) != 1:
        raise SystemExit(f"README.md: {len(rows)} rows for {COMP}")
    lines[rows[0]] = row
    return "\n".join(lines)


def check(out: Path) -> int:
    names = {f"{COMP}/{name}" for name, _ in HEADS.values()} | {f"{COMP}/manifest.json", "README.md"}
    present = {p.relative_to(out).as_posix() for p in out.rglob("*") if p.is_file()}
    if present != names:
        print(f"BAD files: missing {sorted(names - present)}, extra {sorted(present - names)}")
        return 1
    listed = {e["file"]: e for e in load(out / COMP / "manifest.json")["files"]}
    bad = 0
    for name in sorted(names):
        path = out / name
        size, digest = path.stat().st_size, sha256(path)
        entry = listed.get(path.name)
        ok = entry is None or (entry["size"], entry["sha256"]) == (size, digest)
        bad += not ok
        print(f"{'OK ' if ok else 'BAD'} {name} {size} {digest}")
    return 1 if bad else 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--base", help="folder with manifest.json (embeddinggemma-2) and README.md of the models repo now")
    ap.add_argument("--src", default="J:/Agent/projects/hf-embedding-1.2/full")
    ap.add_argument("--out", default="K:/scratch/br-r6-tmp/models/stage")
    ap.add_argument("--check", action="store_true")
    a = ap.parse_args()
    out = Path(a.out)
    if a.check:
        return check(out)
    if not a.base:
        ap.error("--base is required")
    base_bytes = (Path(a.base) / "manifest.json").read_bytes()
    base = json.loads(base_bytes)
    if dump(base) != base_bytes:
        raise SystemExit("manifest.json is formatted in another way, the diff would touch every line")
    readme = (Path(a.base) / "README.md").read_bytes().decode("utf-8")
    dst = out / COMP
    dst.mkdir(parents=True, exist_ok=True)
    entries, calibrations = stage_heads(Path(a.src), dst)
    manifest = new_manifest(base, entries, calibrations)
    data = dump(manifest)
    (dst / "manifest.json").write_bytes(data)
    (out / "README.md").write_bytes(new_readme(readme, manifest, len(data)).encode("utf-8"))
    return check(out)


if __name__ == "__main__":
    sys.exit(main())
