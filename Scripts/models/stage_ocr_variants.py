"""Stage the BetterRecall OCR recognisers for the Hugging Face models repo (0.4.5-beta.part2).

Copies the Medium and Lite exports (fp32, fp16, int8) under their shipped names plus
dict-vi.txt into OUT/ocr/, checks each size and SHA-256 against the pins below, and writes
OUT/ocr/manifest.json: the current OCR manifest with the two BetterRecall recognisers and
their files added. Uploading stays a manual step.

    python Scripts/models/stage_ocr_variants.py [--src K:/cache/vi-train] [--base MANIFEST] [--out DIR]
"""
import argparse
import hashlib
import json
import os
import shutil
import sys
from pathlib import Path

# (source under --src, shipped name, size, sha256)
FILES = [
    ("models/medium-v3-b04/rec-fp32.onnx", "rec-br.onnx", 76665093,
     "537555d600b98ad8bd1a89f1a8f4a761ea98d9db6ce71066fae4a2a7cdf10da4"),
    ("models/medium-v3-b04/rec-fp16.onnx", "rec-br.fp16.onnx", 38400933,
     "4234f8e6cda938bff7702a0c29682e396ad1ad8d736fc6d034fa5ec1f8e33c98"),
    ("models/medium-v3-b04/rec-int8-plain.onnx", "rec-br.int8.onnx", 19766315,
     "5de2537a9c8a953b7885a9c7f12111392b95058f63890eac6f8e293c1ece64df"),
    ("models/lite-v3-b03/rec-fp32.onnx", "rec-br-lite.onnx", 21241441,
     "1d9a3eb1afa03cb0e9da4909b9b3866dda7213c26424fd841f62fb2f2d6ff0ba"),
    ("models/lite-v3-b03/rec-fp16.onnx", "rec-br-lite.fp16.onnx", 10685095,
     "12adaa55a69cf0612c82d1c98cedaee7c2f4fe1dad459edd1fe035994d116670"),
    ("models/lite-v3-b03/rec-int8-G.onnx", "rec-br-lite.int8.onnx", 6289371,
     "900fd7c9390a40b5e61678f8c78945057e277d723e64b0fb406233fca30985b4"),
    ("model/dict-vi.txt", "dict-vi.txt", 75299,
     "3f90319ec2b643de5122efe7f4c263ba77141d8d637297098a6939eb5dd9e653"),
]
SOURCE = {
    "medium": "https://huggingface.co/Celarvel/BetterRecall-OCR-1.0",
    "lite": "https://huggingface.co/Celarvel/BetterRecall-OCR-1.0-Lite",
}
LANGS = ["zh", "en", "ja", "latin", "vi"]
CLASSES = 18798


def sha256(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", default="K:/cache/vi-train")
    ap.add_argument("--base", default=os.path.expandvars(
        r"%LOCALAPPDATA%\BetterRecall\models\ocr\manifest.json"))
    ap.add_argument("--out", default="K:/scratch/br-feat/ocr-hf")
    a = ap.parse_args()
    out = Path(a.out) / "ocr"
    out.mkdir(parents=True, exist_ok=True)
    m = json.loads(Path(a.base).read_text(encoding="utf-8"))
    rec = [r for r in m["ocr"]["rec"] if not r.get("model")]
    files = [f for f in m["files"] if not f["file"].startswith(("rec-br", "dict-vi"))]
    bad = 0
    for rel, name, size, want in FILES:
        src = Path(a.src) / rel
        dst = out / name
        if not dst.is_file() or dst.stat().st_size != size:
            shutil.copyfile(src, dst)
        got = sha256(dst)
        ok = dst.stat().st_size == size and got == want
        bad += not ok
        print(f"{'ok ' if ok else 'BAD'} {name:24} {size:>10} {got}")
        model = "lite" if name.startswith("rec-br-lite") else "medium"
        files.append({"file": name, "size": size, "sha256": got,
                      "source": SOURCE[model] if name != "dict-vi.txt" else SOURCE["medium"]})
    if bad:
        print(f"{bad} file(s) do not match their pins", file=sys.stderr)
        return 1
    main_at = next((i for i, r in enumerate(rec) if r["name"] == "main"), 0)
    for name, file, model in (("br", "rec-br.onnx", "medium"), ("br-lite", "rec-br-lite.onnx", "lite")):
        main_at += 1
        rec.insert(main_at, {"name": name, "file": file, "dict": "dict-vi.txt", "input": "x",
                             "height": 48, "languages": LANGS, "classes": CLASSES,
                             "replacesMain": True, "model": model})
    m["ocr"]["rec"] = rec
    m["files"] = files
    m["id"] = ("PaddlePaddle/PP-OCRv6_small (+ PP-OCRv5 mobile script recognisers, "
               "BetterRecall OCR 1.0 Medium and Lite)")
    mp = out / "manifest.json"
    mp.write_bytes(json.dumps(m, indent=2, ensure_ascii=False).encode("utf-8") + b"\n")
    print(f"manifest.json {mp.stat().st_size} {sha256(mp)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
