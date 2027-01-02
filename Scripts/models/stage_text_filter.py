"""Stage the explicit text model (Celarvel-Text-NSFW-Filter 1.0 Lite, int8) for the Hugging Face models repo.

Copies the int8 model and the licence from --src into OUT/adult-text/, checks the size and SHA-256 pin of the model and
writes OUT/adult-text/manifest.json. The pin must be the one in rust/crates/br-contracts/src/explicit_text.rs.
Uploading stays a manual step.

    python Scripts/models/stage_text_filter.py --src DIR [--out DIR]
"""
import argparse
import json
import shutil
import sys
from pathlib import Path

from common import sha256

PIN = (4356475, "ce3f09c75a778096c3267427a074de19f8975f5638d994393ea2637cc00e9528")
MODEL_ID = "Celarvel/Celarvel-Text-NSFW-Filter-1.0-Lite"
MODEL_REVISION = "c99cc84fbd81d8b77e383333a499c37cd782bc93"
KEEP = ("languages", "input", "output", "window", "step", "title_max", "combine", "screen_rule", "limits")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True)
    ap.add_argument("--out", default="K:/scratch/text-filter-hf")
    a = ap.parse_args()

    src = Path(a.src)
    out = Path(a.out) / "adult-text"
    out.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src / "model-int8.onnx", out / "model.onnx")
    shutil.copyfile(src / "LICENSE", out / "LICENSE")
    got = ((out / "model.onnx").stat().st_size, sha256(out / "model.onnx"))
    if got != PIN:
        print(f"model.onnx does not match its pin: {got}", file=sys.stderr)
        return 1

    full = json.loads((src / "manifest.json").read_text(encoding="utf-8"))
    m = {
        "name": "adult-text",
        "id": MODEL_ID,
        "revision": MODEL_REVISION,
        "source": f"https://huggingface.co/{MODEL_ID}",
        "licence": "Apache-2.0",
        "precisions": ["int8"],
        "textFilter": {"file": "model.onnx", **{k: full[k] for k in KEEP}},
        "files": [
            {"file": n, "size": (out / n).stat().st_size, "sha256": sha256(out / n)} for n in ("model.onnx", "LICENSE")
        ],
    }
    (out / "manifest.json").write_bytes(json.dumps(m, indent=2, ensure_ascii=False).encode("utf-8") + b"\n")
    for f in sorted(out.iterdir()):
        print(f"{f.name:14} {f.stat().st_size:>9} {sha256(f)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
