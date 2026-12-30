"""Stage the fine-tuned NER model (full + CPU INT8 mix) for the Hugging Face models repo.

Copies the files of BetterRecall-NER-2.0 from --src into OUT/ner/, checks size and SHA-256 pins of
both model files and the tokenizer, and writes OUT/ner/manifest.json. The labels and settings of the
manifest come from --base, the manifest of an earlier version; the labels must match config.json.
Uploading stays a manual step.

    python Scripts/models/stage_ner.py --src DIR --base MANIFEST [--out DIR]
"""
import argparse
import json
import shutil
import sys
from pathlib import Path

from common import sha256

FULL_PIN = (140083744, "c3aede4232587414aaa9b50131b6886b95e67ea9f4872a3d57d5e7888fa69bf6")
INT8_PIN = (116791676, "3a3c510d3a02485b1f601137f4bca1d635dd6ac8c8ba5bb9e09b9b407da99666")
TOKENIZER_PIN = (12565925, "c426c944de9a63a16fbca4b211b7fa52a0489b2760af234b047bcc448193a050")
CPU_FILE = "model-int8-mixed.onnx"
MODEL_ID = "Celarvel/BetterRecall-NER-2.0"
MODEL_REVISION = "46ce501c1244b455e424a33bbf271a6e922b9001"
MODEL_SOURCE = f"https://huggingface.co/{MODEL_ID}/tree/{MODEL_REVISION}"
BASE_MODEL = "Wismut/nym-pii-multilingual-small@4348999cd3c2e20c49615e9af7c6bbb45b64cd85"

FILES = [
    ("model.onnx", FULL_PIN),
    (CPU_FILE, INT8_PIN),
    ("tokenizer.json", TOKENIZER_PIN),
    ("config.json", None),
    ("LICENSE", None),
]


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", required=True)
    ap.add_argument("--base", required=True)
    ap.add_argument("--out", default="K:/scratch/ner-hf")
    a = ap.parse_args()

    src = Path(a.src)
    out = Path(a.out) / "ner"
    out.mkdir(parents=True, exist_ok=True)

    m = json.loads(Path(a.base).read_text(encoding="utf-8"))
    id2label = json.loads((src / "config.json").read_text(encoding="utf-8"))["id2label"]
    if [id2label[str(i)] for i in range(len(id2label))] != m["ner"]["labels"]:
        print("the labels of config.json and the base manifest differ", file=sys.stderr)
        return 1

    bad = 0
    staged: dict[str, tuple[int, str]] = {}
    print(f"Folder: {out}")
    print(f"{'Status':6} {'File':22} {'Size':>12} {'SHA-256'}")
    for name, pin in FILES:
        dst = out / name
        shutil.copyfile(src / name, dst)
        size, got = dst.stat().st_size, sha256(dst)
        ok = pin is None or (size, got) == pin
        bad += not ok
        staged[name] = (size, got)
        print(f"{'ok' if ok else 'BAD':6} {name:22} {size:>12} {got}")

    if bad:
        print(f"{bad} file(s) do not match their pins", file=sys.stderr)
        return 1

    ner = m["ner"]
    new_ner = {}
    for k, v in ner.items():
        if k == "cpuFile":
            continue
        new_ner[k] = v
        if k == "file":
            new_ner["cpuFile"] = CPU_FILE
    if "cpuFile" not in new_ner:
        new_ner["cpuFile"] = CPU_FILE
    m["ner"] = new_ner

    m["id"] = MODEL_ID
    m["revision"] = MODEL_REVISION
    m["source"] = MODEL_SOURCE
    m["baseModel"] = BASE_MODEL

    files = []
    for name in ("model.onnx", CPU_FILE, "tokenizer.json", "config.json"):
        size, got = staged[name]
        files.append({"file": name, "size": size, "sha256": got, "source": MODEL_SOURCE})
    m["files"] = files

    mp = out / "manifest.json"
    mp.write_bytes(json.dumps(m, indent=2, ensure_ascii=False).encode("utf-8") + b"\n")
    mp_size = mp.stat().st_size
    mp_sha = sha256(mp)
    print(f"{'ok':6} {'manifest.json':20} {mp_size:>12} {mp_sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
